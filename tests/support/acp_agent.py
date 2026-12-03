"""A stand-in for an ACP agent, for tests: it speaks the protocol over stdin
and stdout and asks for permission before it "runs" a tool."""
import json
import sys


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": body}})


def prompt_text(params):
    return " ".join(b.get("text", "") for b in params["prompt"] if b["type"] == "text")


mode = "default"


for line in sys.stdin:
    message = json.loads(line)
    method, ident = message.get("method"), message.get("id")
    if method == "initialize":
        send({"jsonrpc": "2.0", "id": ident,
              "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": ident, "result": {"sessionId": "s1", "modes": {
            "currentModeId": mode,
            "availableModes": [
                {"id": "default", "name": "Manual", "description": "Ask before acting"},
                {"id": "bypassPermissions", "name": "Bypass", "description": "Never ask"}]}}})
    elif method == "session/set_mode":
        mode = message["params"]["modeId"]
        update("s1", {"sessionUpdate": "current_mode_update", "currentModeId": mode})
        send({"jsonrpc": "2.0", "id": ident, "result": {}})
    elif method == "session/prompt":
        text = prompt_text(message["params"])
        update("s1", {"sessionUpdate": "agent_message_chunk",
                      "content": {"type": "text", "text": "You said: " + text + ". "}})
        update("s1", {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Terminal",
                      "kind": "execute", "status": "pending", "rawInput": {},
                      "_meta": {"claudeCode": {"toolName": "Bash"}}})
        if mode == "bypassPermissions":
            update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                          "status": "completed", "rawInput": {"command": "echo hi"}, "rawOutput": "hi"})
            update("s1", {"sessionUpdate": "agent_message_chunk",
                          "content": {"type": "text", "text": "Permission: bypass"}})
            send({"jsonrpc": "2.0", "id": ident, "result": {"stopReason": "end_turn"}})
            continue
        send({"jsonrpc": "2.0", "id": 900, "method": "session/request_permission",
              "params": {"sessionId": "s1",
                         "toolCall": {"toolCallId": "t1", "title": "echo hi",
                                      "rawInput": {"command": "echo hi"},
                                      "_meta": {"claudeCode": {"toolName": "Bash"}}},
                         "options": [{"optionId": "allow", "name": "Yes", "kind": "allow_once"},
                                     {"optionId": "reject", "name": "No", "kind": "reject_once"}]}})
        # The turn goes on when the permission is answered.
        update("s1", {"sessionUpdate": "usage_update", "used": 12400, "size": 1000000,
                      "cost": {"amount": 0.0123, "currency": "USD"},
                      "_meta": {"_claude/rateLimit": {"unifiedWindows": {"five_hour": {"utilization": 0.05}}}}})
        pending = (ident, text)
    elif ident == 900 and "result" in message:
        outcome = message["result"]["outcome"]
        chosen = outcome.get("optionId", outcome["outcome"])
        update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "t1",
                      "status": "completed" if chosen == "allow" else "failed",
                      "rawInput": {"command": "echo hi"}, "rawOutput": "hi"})
        update("s1", {"sessionUpdate": "agent_message_chunk",
                      "content": {"type": "text", "text": "Permission: " + chosen}})
        send({"jsonrpc": "2.0", "id": pending[0], "result": {"stopReason": "end_turn"}})
    elif ident is not None and method:
        send({"jsonrpc": "2.0", "id": ident,
              "error": {"code": -32601, "message": "unknown method " + method}})
