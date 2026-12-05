#!/usr/bin/env python3
"""Offline Codex app-server fixture for the isolated T3 integration test."""

import json
import os
import pathlib
import sys
import time
import uuid

args = sys.argv[1:]
if "--version" in args:
    print("codex-cli 0.175.0")
    sys.exit(0)
if "--help" in args:
    sys.exit(0)
if "exec" in args:
    path = pathlib.Path(args[args.index("--output-last-message") + 1])
    schema_path = pathlib.Path(args[args.index("--output-schema") + 1])
    schema = json.loads(schema_path.read_text())
    sys.stdin.read()
    generated = ({"subject": "test(core): exercise isolated commit", "body": ""}
                 if "subject" in schema.get("properties", {})
                 else {"title": "Generated isolated title"})
    path.write_text(json.dumps(generated))
    sys.exit(0)

def emit(frame):
    print(json.dumps(frame), flush=True)

def response(request_id, result):
    emit({"id": request_id, "result": result})

def notify(method, **params):
    emit({"method": method, "params": params})

def turn(turn_id, status):
    now = int(time.time())
    return {"id": turn_id, "items": [], "itemsView": "notLoaded", "status": status,
            "error": None, "startedAt": now, "completedAt": None if status == "inProgress" else now,
            "durationMs": None}

def finish(thread_id, turn_id, status="completed"):
    notify("turn/completed", threadId=thread_id, turn=turn(turn_id, status))

def thread(thread_id, cwd):
    now = int(time.time())
    return {"id": thread_id, "sessionId": thread_id, "projectId": None, "forkedFromId": None,
            "preview": "", "ephemeral": False, "modelProvider": "openai", "createdAt": now,
            "updatedAt": now, "status": {"type": "idle"}, "path": None, "cwd": cwd,
            "cliVersion": "0.175.0", "source": "vscode", "threadSource": None,
            "agentNickname": None, "agentRole": None, "gitInfo": None, "name": None, "turns": []}

def usage(thread_id, turn_id, count):
    totals = {"totalTokens": count, "inputTokens": count - 100, "cachedInputTokens": 10,
              "outputTokens": 100, "reasoningOutputTokens": 5}
    notify("thread/tokenUsage/updated", threadId=thread_id, turnId=turn_id,
           tokenUsage={"total": totals, "last": totals, "modelContextWindow": 400000})

def answer(thread_id, turn_id):
    item_id = str(uuid.uuid4())
    item = {"type": "agentMessage", "id": item_id, "text": "", "phase": "final_answer",
            "memoryCitation": None}
    notify("item/started", threadId=thread_id, turnId=turn_id, item=item)
    notify("item/agentMessage/delta", threadId=thread_id, turnId=turn_id,
           itemId=item_id, delta="Isolated response")
    item["text"] = "Isolated response"
    notify("item/completed", threadId=thread_id, turnId=turn_id, item=item)
    usage(thread_id, turn_id, 236000)
    finish(thread_id, turn_id)

pending = {}
for line in sys.stdin:
    frame = json.loads(line)
    request_id = frame.get("id")
    method = frame.get("method")
    params = frame.get("params") or {}
    if request_id is None:
        continue
    if method is None:
        request = pending.pop(request_id, None)
        if request is None:
            continue
        step, thread_id, turn_id = request
        if step == "approval":
            pending["question"] = ("question", thread_id, turn_id)
            emit({"id": "question", "method": "item/tool/requestUserInput", "params": {
                "threadId": thread_id, "turnId": turn_id, "itemId": str(uuid.uuid4()),
                "isBlocking": True, "questions": [{
                    "id": "choice", "header": "Choice", "question": "Which option?",
                    "options": [{"label": "A", "description": "Option A"}]}]}})
        else:
            answer(thread_id, turn_id)
        continue

    thread_id = params.get("threadId")
    if method == "initialize":
        response(request_id, {"userAgent": "codex/0.175.0", "codexHome": os.environ.get("CODEX_HOME", "/tmp"),
                              "platformFamily": "unix", "platformOs": "linux"})
    elif method == "account/read":
        response(request_id, {"account": {"type": "apiKey"}, "requiresOpenaiAuth": False})
    elif method == "model/list":
        response(request_id, {"data": [], "nextCursor": None})
    elif method == "skills/list":
        response(request_id, {"data": []})
    elif method == "config/read":
        response(request_id, {"config": {}, "origins": {}})
    elif method == "thread/unsubscribe":
        response(request_id, {"status": "unsubscribed"})
    elif method in ("thread/start", "thread/resume", "thread/read"):
        cwd = params.get("cwd") or os.getcwd()
        response(request_id, {"thread": thread(thread_id or str(uuid.uuid4()), cwd),
                              "model": "gpt-5.4", "modelProvider": "openai", "serviceTier": None,
                              "cwd": cwd, "instructionSources": [], "approvalPolicy": "on-request",
                              "approvalsReviewer": "user", "sandbox": {"type": "dangerFullAccess"},
                              "reasoningEffort": "medium"})
    elif method == "turn/start":
        turn_id = str(uuid.uuid4())
        response(request_id, {"turn": turn(turn_id, "inProgress")})
        notify("turn/started", threadId=thread_id, turn=turn(turn_id, "inProgress"))
        text = " ".join(item.get("text", "") for item in params.get("input", []))
        if "hold for approval" in text:
            pending["approval"] = ("approval", thread_id, turn_id)
            emit({"id": "approval", "method": "item/commandExecution/requestApproval", "params": {
                "threadId": thread_id, "turnId": turn_id, "itemId": str(uuid.uuid4()),
                "command": "printf fixture", "startedAtMs": 0, "reason": "Test approval"}})
        else:
            answer(thread_id, turn_id)
    elif method == "turn/steer":
        response(request_id, {"turnId": params.get("expectedTurnId")})
    elif method == "turn/interrupt":
        response(request_id, {})
        finish(thread_id, params["turnId"], "interrupted")
    elif method == "thread/compact/start":
        response(request_id, {})
        turn_id = str(uuid.uuid4())
        notify("turn/started", threadId=thread_id, turn=turn(turn_id, "inProgress"))
        item = {"type": "contextCompaction", "id": str(uuid.uuid4())}
        notify("item/started", threadId=thread_id, turnId=turn_id, item=item)
        notify("item/completed", threadId=thread_id, turnId=turn_id, item=item)
        usage(thread_id, turn_id, 2000)
        finish(thread_id, turn_id)
    else:
        response(request_id, {})
