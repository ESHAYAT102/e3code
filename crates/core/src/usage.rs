use crate::auth::iso;
use crate::rpc::Rpc;
use crate::{UsageBucket, UsageSummary};
use chrono::{DateTime, Datelike, Days, Local, NaiveDate, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::Path;
use std::time::Duration;

const HOUR_MS: i64 = 3_600_000;
const SCAN_TIMEOUT: Duration = Duration::from_secs(300);
const PROVIDERS: &[&str] = &[
    "claude",
    "codex",
    "grok",
    "cursor",
    "opencode",
    "antigravity",
    "pi",
    "muse",
];

struct Window {
    input: Value,
    slots: Vec<String>,
    hourly: bool,
}

fn zoneinfo_name(value: &str) -> Option<&str> {
    let value = value.trim().trim_start_matches(':');
    let name = value
        .split_once("/zoneinfo/")
        .map_or(value, |(_, name)| name);
    let name = name
        .strip_prefix("posix/")
        .or_else(|| name.strip_prefix("right/"))
        .unwrap_or(name);
    if !name.split('/').all(|part| {
        !part.is_empty()
            && part
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
    }) {
        return None;
    }
    ["/usr/share/zoneinfo", "/usr/share/lib/zoneinfo"]
        .iter()
        .any(|dir| Path::new(dir).join(name).is_file())
        .then_some(name)
}

fn local_zone() -> Option<String> {
    if let Ok(zone) = std::env::var("TZ") {
        return zoneinfo_name(&zone)
            .map(str::to_owned)
            .or_else(|| zone_from_path(zone.strip_prefix(':').unwrap_or(&zone)));
    }
    zone_from_path("/etc/localtime").or_else(|| {
        let zone = std::fs::read_to_string("/etc/timezone").ok()?;
        zoneinfo_name(&zone).map(str::to_owned)
    })
}

fn zone_from_path(path: &str) -> Option<String> {
    if !Path::new(path).is_absolute() {
        return None;
    }
    let path = std::fs::canonicalize(path).ok()?;
    zoneinfo_name(path.to_str()?).map(str::to_owned)
}

fn make_window(
    days: u32,
    now: DateTime<Utc>,
    zone: &str,
    local_date: impl Fn(DateTime<Utc>) -> NaiveDate,
) -> Result<Window, String> {
    let preceding = days
        .checked_sub(1)
        .ok_or("Usage requires at least one day")?;
    if days == 1 {
        let until = now.timestamp_millis().div_euclid(60_000) * 60_000;
        let since = until - 24 * HOUR_MS;
        let date_at = |millis| {
            DateTime::from_timestamp_millis(millis)
                .map(&local_date)
                .ok_or("Usage date is out of range")
        };
        return Ok(Window {
            input: json!({
                "sinceDay": date_at(since)?.to_string(),
                "untilDay": date_at(until)?.to_string(),
                "timeZone": zone,
                "resolution": "hour",
                "sinceTime": iso(since)?,
                "untilTime": iso(until)?,
            }),
            slots: (0..24)
                .map(|hour| iso(since + hour * HOUR_MS))
                .collect::<Result<_, _>>()?,
            hourly: true,
        });
    }

    let today = local_date(now);
    let start = today
        .checked_sub_days(Days::new(preceding.into()))
        .filter(|day| day.year() >= 0)
        .ok_or("Usage date is out of range")?;
    Ok(Window {
        input: json!({
            "sinceDay": start.to_string(),
            "untilDay": today.to_string(),
            "timeZone": zone,
            "resolution": "day",
        }),
        slots: start
            .iter_days()
            .take(days as usize)
            .map(|day| day.to_string())
            .collect(),
        hourly: false,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Scan {
    contract_version: u32,
    #[serde(deserialize_with = "compatible_array")]
    sources: Vec<Source>,
    #[serde(deserialize_with = "compatible_array")]
    buckets: Vec<Bucket>,
    pricing: Pricing,
    #[serde(default, deserialize_with = "compatible_array")]
    access_requests: Vec<AccessRequest>,
}

fn compatible_array<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: serde::de::DeserializeOwned,
{
    Ok(Vec::<Value>::deserialize(deserializer)?
        .into_iter()
        .filter_map(|value| serde_json::from_value(value).ok())
        .collect())
}

fn usage_provider<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let provider = String::deserialize(deserializer)?;
    if PROVIDERS.contains(&provider.as_str()) {
        Ok(provider)
    } else {
        Err(serde::de::Error::custom("unknown usage provider"))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Source {
    fingerprint: Fingerprint,
    status: Status,
    distinct_sessions: u64,
    message: Option<String>,
    #[serde(default)]
    refreshing: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Fingerprint {
    host_id: String,
    #[serde(deserialize_with = "usage_provider")]
    provider: String,
    resolved_home_path: String,
    volume_id: String,
    physical_source_id: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "camelCase")]
enum Status {
    Ok,
    Partial,
    Failed,
    Missing,
}

#[derive(Deserialize)]
struct Pricing {
    status: String,
}

#[derive(Deserialize)]
struct AccessRequest {
    #[serde(deserialize_with = "usage_provider")]
    provider: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Bucket {
    day: String,
    hour_start: Option<String>,
    #[serde(deserialize_with = "usage_provider")]
    provider: String,
    model: String,
    source_path: Option<String>,
    totals: Tokens,
    cost_usd: f64,
    cache_savings_usd: f64,
    category_cost_usd: Option<CategoryCost>,
    unpriced_records: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tokens {
    uncached_input_tokens: u64,
    cached_input_tokens: u64,
    cache_creation_tokens: u64,
    output_tokens: u64,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CategoryCost {
    input: f64,
    cache_read: f64,
    cache_write: f64,
    output: f64,
}

impl Scan {
    fn is_refreshing(&self) -> bool {
        self.sources.iter().any(|source| source.refreshing)
    }
}

/// The Usage page shows a cached answer early, then replaces it with the plain read.
/// The query returns one reply, so only return the last answer in that sequence.
async fn read_scan<F>(mut input: Value, mut read: impl FnMut(Value) -> F) -> Result<Scan, String>
where
    F: Future<Output = Result<Scan, String>>,
{
    let mut provisional = input.clone();
    provisional["provisional"] = json!(true);
    if let Ok(saved) = read(provisional).await
        && !saved.is_refreshing()
    {
        return Ok(saved);
    }

    let scan = read(input.clone()).await?;
    if !scan.is_refreshing() {
        return Ok(scan);
    }

    input["awaitRefresh"] = json!(true);
    Ok(read(input).await.unwrap_or(scan))
}

pub(crate) async fn query(rpc: &Rpc, days: u32) -> Result<UsageSummary, String> {
    let now = Utc::now();
    let zone = local_zone();
    let mut window = make_window(days, now, zone.as_deref().unwrap_or("UTC"), |instant| {
        if zone.is_some() {
            instant.with_timezone(&Local).date_naive()
        } else {
            instant.date_naive()
        }
    })?;
    let settings = rpc.call("server.getSettings", json!({})).await?;
    if let Some(filter) = settings
        .get("usageModelFilter")
        .filter(|value| value.is_object())
    {
        window.input["modelFilter"] = filter.clone();
    }

    let scan = read_scan(std::mem::take(&mut window.input), |input| async move {
        let value = rpc
            .call_with_timeout("server.getUsageSummary", input, SCAN_TIMEOUT)
            .await?;
        tokio::task::spawn_blocking(move || {
            serde_json::from_value(value).map_err(|_| "Invalid usage summary from T3 Code".into())
        })
        .await
        .map_err(|_| "Could not decode the usage summary".to_owned())?
    })
    .await?;
    tokio::task::spawn_blocking(move || merge(window, scan))
        .await
        .map_err(|_| "Could not merge the usage summary".into())
}

fn root(parent: &mut [usize], mut index: usize) -> usize {
    while index != parent[index] {
        parent[index] = parent[parent[index]];
        index = parent[index];
    }
    index
}

/// A legacy fingerprint or a provider-scoped physical ID can identify the same directory.
fn source_owners(sources: &[Source]) -> Vec<&Source> {
    let mut legacy = HashMap::new();
    let mut physical = HashMap::new();
    let mut parent: Vec<_> = (0..sources.len()).collect();
    for (index, source) in sources.iter().enumerate() {
        let key = &source.fingerprint;
        let legacy_match = legacy.insert(
            (
                &key.host_id,
                &key.provider,
                &key.resolved_home_path,
                &key.volume_id,
            ),
            index,
        );
        let physical_match = key
            .physical_source_id
            .as_ref()
            .and_then(|id| physical.insert((&key.provider, id), index));
        for other in [legacy_match, physical_match].into_iter().flatten() {
            let other = root(&mut parent, other);
            let current = root(&mut parent, index);
            parent[other] = current;
        }
    }

    let mut owners: BTreeMap<usize, &Source> = BTreeMap::new();
    for (index, source) in sources.iter().enumerate() {
        if source.status != Status::Missing {
            let owner = owners.entry(root(&mut parent, index)).or_insert(source);
            // Within one server's scan, equally healthy sources keep their server order.
            if source.status < owner.status {
                *owner = source;
            }
        }
    }
    owners.into_values().collect()
}

fn merge(window: Window, scan: Scan) -> UsageSummary {
    let mut summary = UsageSummary {
        slots: window.slots,
        ..UsageSummary::default()
    };
    if !(4..=6).contains(&scan.contract_version) {
        summary.notes.push(format!(
            "Usage data version {} is unsupported and excluded from totals.",
            scan.contract_version
        ));
        return summary;
    }

    let mut notes = BTreeSet::new();
    if scan.is_refreshing() {
        notes.insert("Some sources are still refreshing. Usage may be incomplete.".into());
    }
    if scan.pricing.status == "unavailable" {
        notes.insert("Usage prices are unavailable.".into());
    }
    for request in scan.access_requests {
        notes.insert(format!("Usage access required for {}.", request.provider));
    }
    for source in &scan.sources {
        if matches!(source.status, Status::Partial | Status::Failed)
            || source.fingerprint.provider == "cursor"
        {
            if let Some(message) = source.message.as_ref() {
                notes.insert(format!("{}: {message}", source.fingerprint.provider));
            } else if matches!(source.status, Status::Partial | Status::Failed) {
                notes.insert(format!(
                    "Usage may be incomplete for {}.",
                    source.fingerprint.provider
                ));
            }
        }
    }

    let mut sessions = BTreeMap::<_, u64>::new();
    let mut paths = HashSet::new();
    for source in source_owners(&scan.sources) {
        let key = &source.fingerprint;
        *sessions.entry(key.provider.as_str()).or_default() += source.distinct_sessions;
        paths.insert((key.provider.as_str(), key.resolved_home_path.as_str()));
    }

    let slots: HashSet<_> = summary.slots.iter().map(String::as_str).collect();
    let mut buckets = BTreeMap::<_, UsageBucket>::new();
    for bucket in scan.buckets {
        let owned = match bucket.source_path.as_deref() {
            Some(path) => paths.contains(&(bucket.provider.as_str(), path)),
            None => sessions.contains_key(bucket.provider.as_str()),
        };
        if !owned {
            continue;
        }
        let slot = if window.hourly {
            let Some(hour) = bucket.hour_start else {
                continue;
            };
            hour
        } else {
            bucket.day
        };
        if !slots.contains(slot.as_str()) {
            continue;
        }
        if bucket.unpriced_records > 0 {
            notes.insert("Some usage records could not be priced.".into());
        }
        let total = buckets
            .entry((slot, bucket.provider, bucket.model))
            .or_default();
        total.uncached_input += bucket.totals.uncached_input_tokens;
        total.cached_input += bucket.totals.cached_input_tokens;
        total.cache_write += bucket.totals.cache_creation_tokens;
        total.output += bucket.totals.output_tokens;
        total.cost_usd += bucket.cost_usd;
        total.cache_savings_usd += bucket.cache_savings_usd;
        if let Some(cost) = bucket.category_cost_usd {
            let costs = [cost.input, cost.cache_read, cost.cache_write, cost.output];
            for (total, cost) in total.category_cost_usd.iter_mut().zip(costs) {
                *total += cost;
            }
        }
    }

    summary.buckets = buckets
        .into_iter()
        .map(|((slot, provider, model), totals)| UsageBucket {
            slot,
            provider,
            model,
            ..totals
        })
        .collect();
    summary.sessions = sessions
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(provider, count)| (provider.to_owned(), count))
        .collect();
    summary.notes = notes.into_iter().collect();
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn daily_window_includes_today_in_the_local_zone() {
        let now = Utc.with_ymd_and_hms(2026, 12, 5, 20, 47, 31).unwrap();
        let local = chrono::FixedOffset::east_opt(6 * 3600).unwrap();
        let window = make_window(7, now, "Asia/Dhaka", |instant| {
            instant.with_timezone(&local).date_naive()
        })
        .unwrap();
        assert_eq!(
            window.input,
            json!({
                "sinceDay": "2026-11-30", "untilDay": "2026-12-06",
                "timeZone": "Asia/Dhaka", "resolution": "day"
            })
        );
        assert_eq!(window.slots.len(), 7);
        assert_eq!(window.slots[0], "2026-11-30");
        assert_eq!(window.slots[6], "2026-12-06");
        assert!(make_window(0, now, "UTC", |instant| instant.date_naive()).is_err());
    }

    #[test]
    fn rolling_window_keeps_24_distinct_hours_across_the_dst_transition() {
        let now = Utc.with_ymd_and_hms(2026, 11, 1, 14, 35, 31).unwrap();
        let transition = Utc.with_ymd_and_hms(2026, 11, 1, 6, 0, 0).unwrap();
        let window = make_window(1, now, "America/New_York", |instant| {
            let offset = if instant < transition { -4 } else { -5 };
            instant
                .with_timezone(&chrono::FixedOffset::east_opt(offset * 3600).unwrap())
                .date_naive()
        })
        .unwrap();
        assert_eq!(
            window.input,
            json!({
                "sinceDay": "2026-10-31", "untilDay": "2026-11-01",
                "timeZone": "America/New_York", "resolution": "hour",
                "sinceTime": "2026-10-31T14:35:00.000Z", "untilTime": "2026-11-01T14:35:00.000Z"
            })
        );
        assert_eq!(window.slots.len(), 24);
        assert_eq!(window.slots[0], "2026-10-31T14:35:00.000Z");
        assert_eq!(window.slots[15], "2026-11-01T05:35:00.000Z");
        assert_eq!(window.slots[16], "2026-11-01T06:35:00.000Z");
        assert_eq!(window.slots[23], "2026-11-01T13:35:00.000Z");
    }

    fn source(path: &str, physical: Option<&str>, status: &str, sessions: u64) -> Value {
        json!({
            "fingerprint": {
                "hostId": "host", "provider": "codex", "resolvedHomePath": path,
                "volumeId": "1", "physicalSourceId": physical
            },
            "status": status,
            "distinctSessions": sessions
        })
    }

    fn bucket(path: Option<&str>, day: &str, input: u64) -> Value {
        json!({
            "sourcePath": path, "day": day, "provider": "codex", "model": "main-model",
            "totals": {
                "uncachedInputTokens": input, "cachedInputTokens": 20, "cacheCreationTokens": 3,
                "outputTokens": 10, "reasoningTokens": 5
            },
            "costUsd": 1.0, "cacheSavingsUsd": 0.2,
            "categoryCostUsd": {"input": 0.5, "cacheRead": 0.1, "cacheWrite": 0.1, "output": 0.3},
            "sessions": 50, "unpricedRecords": 0
        })
    }

    #[test]
    fn merges_owned_cells_and_uses_distinct_sessions_from_source_scans() {
        let mut older_bucket = bucket(None, "2026-12-04", 5);
        older_bucket["categoryCostUsd"] = Value::Null;
        let mut unknown_bucket = bucket(None, "2026-12-05", 1000);
        unknown_bucket["provider"] = json!("future-provider");
        let scan = serde_json::from_value(json!({
            "contractVersion": 6,
            "pricing": {"status": "fresh"},
            "sources": [
                source("/mount/duplicate", Some("shared"), "partial", 45),
                source("/good", Some("shared"), "ok", 2),
                source("/other", Some("independent"), "ok", 3),
                source("/missing", None, "missing", 80)
            ],
            "buckets": [
                bucket(Some("/mount/duplicate"), "2026-12-05", 80),
                bucket(Some("/missing"), "2026-12-05", 90),
                bucket(Some("/good"), "2026-12-05", 10),
                bucket(Some("/other"), "2026-12-05", 15),
                older_bucket,
                unknown_bucket
            ]
        }))
        .unwrap();
        let now = Utc.with_ymd_and_hms(2026, 12, 5, 12, 0, 0).unwrap();
        let window = make_window(3, now, "UTC", |d| d.date_naive()).unwrap();
        let summary = merge(window, scan);
        assert_eq!(summary.slots, ["2026-12-03", "2026-12-04", "2026-12-05"]);
        assert_eq!(summary.sessions, [("codex".into(), 5)]);
        assert_eq!(summary.buckets.len(), 2);
        assert_eq!(summary.buckets[0].slot, "2026-12-04");
        assert_eq!(summary.buckets[0].uncached_input, 5);
        assert_eq!(summary.buckets[0].category_cost_usd, [0.0; 4]);
        let merged = &summary.buckets[1];
        assert_eq!((&*merged.provider, &*merged.model), ("codex", "main-model"));
        assert_eq!(
            (
                merged.uncached_input,
                merged.cached_input,
                merged.cache_write,
                merged.output
            ),
            (25, 40, 6, 20)
        );
        assert_eq!(merged.cost_usd, 2.0);
        assert_eq!(merged.cache_savings_usd, 0.4);
        assert_eq!(merged.category_cost_usd, [1.0, 0.2, 0.2, 0.6]);
    }

    #[test]
    fn source_identity_combines_legacy_and_physical_aliases_transitively() {
        let sources: Vec<Source> = serde_json::from_value(json!([
            source("/first", Some("shared"), "partial", 50),
            source("/first", Some("other-scope"), "missing", 0),
            source("/second", Some("other-scope"), "ok", 2)
        ]))
        .unwrap();
        let owners = source_owners(&sources);
        assert_eq!(owners.len(), 1);
        assert_eq!(owners[0].fingerprint.resolved_home_path, "/second");
    }

    fn scan_with_refreshing_source(refreshing: bool) -> Scan {
        let mut source = source("/first", None, "ok", 1);
        source["refreshing"] = json!(refreshing);
        serde_json::from_value(json!({
            "contractVersion": 6, "sources": [source], "buckets": [],
            "pricing": {"status": "fresh"}
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn refreshing_sources_trigger_plain_and_waiting_reads_with_the_same_filter() {
        let input =
            json!({"modelFilter": {"include": [{"provider": "codex", "model": "original-model"}]}});
        let mut requests = Vec::new();
        let scan = read_scan(input.clone(), |payload| {
            requests.push(payload);
            std::future::ready(Ok(scan_with_refreshing_source(requests.len() < 3)))
        })
        .await
        .unwrap();
        assert!(!scan.is_refreshing());
        let mut provisional = input.clone();
        provisional["provisional"] = json!(true);
        let mut waiting = input.clone();
        waiting["awaitRefresh"] = json!(true);
        assert_eq!(requests, [provisional, input, waiting]);
    }

    #[tokio::test]
    async fn a_failed_waiting_read_preserves_the_plain_summary() {
        let mut requests = 0;
        let scan = read_scan(json!({}), |_| {
            requests += 1;
            std::future::ready(match requests {
                1 => Err("No provisional summary".into()),
                2 => Ok(scan_with_refreshing_source(true)),
                _ => Err("Refresh failed".into()),
            })
        })
        .await
        .unwrap();
        assert_eq!(requests, 3);
        assert!(scan.is_refreshing());
    }
}
