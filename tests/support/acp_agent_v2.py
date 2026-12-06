"""A stand-in for an ACP agent of protocol 2, for tests. A message that says
"background command" starts a command that goes on after the prompt is
answered; the agent stops it when it receives terminal/cancel."""
import json
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def update(body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": "s2", "update": body}})


def state(name, background=(), **more):
    update({"sessionUpdate": "state_update", "state": name,
            "background": [{"type": "terminal", "terminalId": t} for t in background], **more})


def text(params):
    return " ".join(b.get("text", "") for b in params["prompt"] if b["type"] == "text")


for line in sys.stdin:
    message = json.loads(line)
    method, ident = message.get("method"), message.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": ident, "result": {
            "protocolVersion": 2, "info": {"name": "fake-v2", "version": "1"}, "capabilities": {}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": ident, "result": {"sessionId": "s2"}})
    elif method == "session/prompt":
        send({"jsonrpc": "2.0", "id": ident, "result": {"messageId": "m1"}})
        state("running", [])
        if "background command" in text(message["params"]):
            update({"sessionUpdate": "terminal_update", "terminalId": "term1",
                    "command": "sleep 60", "capabilities": {"cancel": {}}})
            update({"sessionUpdate": "tool_call_update", "toolCallId": "bc1", "title": "Terminal",
                    "kind": "execute", "status": "completed",
                    "content": [{"type": "terminal", "terminalId": "term1"}]})
            update({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Started."}})
            state("idle", ["term1"], stopReason="end_turn")
        else:
            update({"sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": "Hello from v2."}})
            state("idle", [], stopReason="end_turn")
    elif method == "terminal/cancel":
        update({"sessionUpdate": "terminal_update", "terminalId": "term1",
                "exitStatus": {"signal": "SIGTERM"}})
        send({"jsonrpc": "2.0", "id": ident, "result": {}})
        state("idle", [])
    elif ident is not None and method:
        send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32601, "message": "unknown method " + method}})
