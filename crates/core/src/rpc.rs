use crate::auth::Auth;
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::time::Duration;
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::{Error, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
const LOST: &str = "The connection dropped before the server confirmed the request";

pub(crate) enum Update {
    Data(u64, Vec<Value>),
    End(u64, Result<Value, String>),
}

enum Request {
    Call {
        tag: &'static str,
        payload: Value,
        reply: oneshot::Sender<Result<Value, String>>,
        stream: bool,
    },
    Subscribe {
        id: u64,
        tag: &'static str,
        payload: Value,
    },
    Cancel(u64),
}

#[derive(Clone)]
pub(crate) struct Rpc(mpsc::Sender<Request>);

impl Rpc {
    #[cfg(test)]
    pub(crate) fn mock(
        mut call: impl FnMut(&str, Value) -> Result<Value, String> + Send + 'static,
    ) -> Self {
        let (requests, mut receive) = mpsc::channel(8);
        tokio::spawn(async move {
            while let Some(request) = receive.recv().await {
                if let Request::Call {
                    tag,
                    payload,
                    reply,
                    ..
                } = request
                {
                    let _ = reply.send(call(tag, payload));
                }
            }
        });
        Self(requests)
    }

    pub async fn call(&self, tag: &'static str, payload: Value) -> Result<Value, String> {
        self.call_with_timeout(tag, payload, Duration::from_secs(45))
            .await
    }

    pub async fn call_with_timeout(
        &self,
        tag: &'static str,
        payload: Value,
        wait: Duration,
    ) -> Result<Value, String> {
        self.invoke(tag, payload, false, wait).await
    }

    pub async fn stream(&self, tag: &'static str, payload: Value) -> Result<Value, String> {
        self.invoke(tag, payload, true, Duration::from_secs(180))
            .await
    }

    async fn invoke(
        &self,
        tag: &'static str,
        payload: Value,
        stream: bool,
        wait: Duration,
    ) -> Result<Value, String> {
        let (reply, receive) = oneshot::channel();
        self.0
            .send(Request::Call {
                tag,
                payload,
                reply,
                stream,
            })
            .await
            .map_err(|_| LOST.to_owned())?;
        timeout(wait, receive)
            .await
            .map_err(|_| "The server did not confirm the request in time".to_owned())?
            .map_err(|_| LOST.to_owned())?
    }

    pub async fn subscribe(
        &self,
        id: u64,
        tag: &'static str,
        payload: Value,
    ) -> Result<(), String> {
        self.0
            .send(Request::Subscribe { id, tag, payload })
            .await
            .map_err(|_| LOST.into())
    }

    pub async fn cancel(&self, id: u64) {
        let _ = self.0.send(Request::Cancel(id)).await;
    }
}

pub(crate) async fn open(
    auth: &Auth,
) -> Result<(Rpc, mpsc::Receiver<Update>, tokio::task::JoinHandle<()>), crate::ConnectError> {
    let mut url = auth.origin.join("/ws").unwrap();
    let _ = url.set_scheme(if url.scheme() == "https" { "wss" } else { "ws" });
    url.query_pairs_mut()
        .append_pair("orchestrationProtocol", "2")
        .append_pair(
            "clientCapabilities",
            "settingsSecretReferences,httpUsageLimitSources",
        )
        .append_pair("clientDeviceType", "desktop");
    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|_| crate::ConnectError::Failed("Invalid WebSocket endpoint".into()))?;
    let mut bearer = format!("Bearer {}", auth.token())
        .parse::<tokio_tungstenite::tungstenite::http::HeaderValue>()
        .map_err(|_| crate::ConnectError::PairingRequired)?;
    bearer.set_sensitive(true);
    request.headers_mut().insert("authorization", bearer);
    let result = timeout(Duration::from_secs(12), connect_async(request)).await;
    let (socket, _) = match result {
        Ok(Ok(connection)) => connection,
        Ok(Err(Error::Http(response))) if matches!(response.status().as_u16(), 401 | 403) => {
            return Err(crate::ConnectError::PairingRequired);
        }
        Ok(Err(Error::Http(response))) => {
            return Err(crate::ConnectError::Failed(format!(
                "T3 Code rejected the socket upgrade (HTTP {})",
                response.status().as_u16()
            )));
        }
        _ => {
            return Err(crate::ConnectError::Failed(
                "Could not open the authenticated T3 Code socket".into(),
            ));
        }
    };
    let (requests, receive) = mpsc::channel(64);
    let (updates, read) = mpsc::channel(32);
    let task = tokio::spawn(run(socket, receive, updates));
    Ok((Rpc(requests), read, task))
}

struct Pending {
    reply: oneshot::Sender<Result<Value, String>>,
    stream: Option<Vec<Value>>,
}

async fn write(socket: &mut Socket, value: Value) -> Result<(), ()> {
    timeout(
        Duration::from_secs(10),
        socket.send(Message::Text(value.to_string().into())),
    )
    .await
    .map_err(|_| ())?
    .map_err(|_| ())
}

fn request(id: u64, tag: &str, payload: Value) -> Value {
    json!({"_tag":"Request", "id":id.to_string(), "tag":tag, "payload":payload, "headers":[]})
}

fn id(value: &Value) -> Option<u64> {
    value.as_u64().or_else(|| value.as_str()?.parse().ok())
}

fn decode_exit(exit: &Value) -> Result<Value, String> {
    if exit["_tag"] == "Success" {
        return Ok(exit["value"].clone());
    }
    let error = exit["cause"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|cause| {
            cause["error"]["message"]
                .as_str()
                .or(cause["error"]["detail"].as_str())
                .or(cause["error"].as_str())
                .or(cause["error"]["_tag"].as_str())
        })
        .unwrap_or("The server rejected the request");
    Err(error.to_owned())
}

async fn run(
    mut socket: Socket,
    mut requests: mpsc::Receiver<Request>,
    updates: mpsc::Sender<Update>,
) {
    let mut next = 1 << 32;
    let mut pending = HashMap::<u64, Pending>::new();
    let mut subscriptions = std::collections::HashSet::new();
    let mut heartbeat = tokio::time::interval(Duration::from_secs(10));
    let mut last_received = Instant::now();
    loop {
        tokio::select! {
            request_in = requests.recv() => {
                let Some(request_in) = request_in else { break };
                let message = match request_in {
                    Request::Call { tag, payload, reply, stream } => {
                        let id = next;
                        next += 1;
                        pending.insert(id, Pending { reply, stream: stream.then(Vec::new) });
                        request(id, tag, payload)
                    }
                    Request::Subscribe { id, tag, payload } => {
                        subscriptions.insert(id);
                        request(id, tag, payload)
                    }
                    Request::Cancel(id) => {
                        subscriptions.remove(&id);
                        json!({"_tag":"Interrupt", "requestId":id.to_string()})
                    }
                };
                if write(&mut socket, message).await.is_err() { break }
            }
            frame = socket.next() => {
                let Some(Ok(frame)) = frame else { break };
                last_received = Instant::now();
                let data = match frame {
                    Message::Text(text) => serde_json::from_str::<Value>(&text),
                    Message::Binary(bytes) => serde_json::from_slice::<Value>(&bytes),
                    Message::Close(_) => break,
                    Message::Ping(_) => {
                        if socket.flush().await.is_err() { break }
                        continue;
                    }
                    _ => continue,
                };
                let Ok(data) = data else { break };
                let frames = match data {
                    Value::Array(values) => values,
                    value => vec![value],
                };
                let result = handle_frames(&mut socket, &updates, &mut pending, &mut subscriptions, frames).await;
                if result.is_err() { break }
            }
            _ = heartbeat.tick() => {
                if last_received.elapsed() > Duration::from_secs(35) { break }
                if write(&mut socket, json!({"_tag":"Ping"})).await.is_err() { break }
                let expired: Vec<_> = pending.iter().filter_map(|(id, call)| call.reply.is_closed().then_some(*id)).collect();
                for id in expired {
                    pending.remove(&id);
                    if write(&mut socket, json!({"_tag":"Interrupt", "requestId":id.to_string()})).await.is_err() { return }
                }
            }
        }
    }
}

async fn handle_frames(
    socket: &mut Socket,
    updates: &mpsc::Sender<Update>,
    pending: &mut HashMap<u64, Pending>,
    subscriptions: &mut std::collections::HashSet<u64>,
    frames: Vec<Value>,
) -> Result<(), ()> {
    for mut message in frames {
        let tag = message["_tag"].as_str().unwrap_or_default().to_owned();
        if matches!(tag.as_str(), "Defect" | "ClientProtocolError") {
            return Err(());
        }
        let Some(id) = id(&message["requestId"]) else {
            continue;
        };
        match tag.as_str() {
            "Chunk" => {
                if let Value::Array(values) = message["values"].take() {
                    if let Some(call) = pending.get_mut(&id) {
                        if let Some(stream) = &mut call.stream {
                            stream.extend(values)
                        }
                    } else if subscriptions.contains(&id) {
                        updates
                            .send(Update::Data(id, values))
                            .await
                            .map_err(|_| ())?;
                    }
                }
                write(socket, json!({"_tag":"Ack", "requestId":id.to_string()})).await?;
            }
            "Exit" => {
                let result = decode_exit(&message["exit"]);
                if let Some(call) = pending.remove(&id) {
                    let _ = call
                        .reply
                        .send(result.map(|value| call.stream.map(Value::Array).unwrap_or(value)));
                } else if subscriptions.remove(&id) {
                    updates
                        .send(Update::End(id, result))
                        .await
                        .map_err(|_| ())?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn effect_envelopes_use_string_ids_and_flat_failure_causes() {
        assert_eq!(request(1, "example", json!({}))["id"], "1");
        assert_eq!(
            decode_exit(&json!({"_tag":"Success","value":5})),
            Ok(json!(5))
        );
        assert_eq!(
            decode_exit(
                &json!({"_tag":"Failure","cause":[{"_tag":"Fail","error":{"message":"denied"}}]})
            ),
            Err("denied".into())
        );
    }
}
