"""A stand-in for an ACP agent, for tests: it speaks the protocol over stdin
and stdout and asks for permission before it "runs" a tool. A message says
what else it does: "run helper" starts a helper agent, "background helper" one that goes on, "ask me" asks a form of
questions, "crash now" ends the program."""
import json
import os
import sys
import time


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def update(session, body):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": body}})


def prompt_text(params):
    return " ".join(b.get("text", "") for b in params["prompt"] if b["type"] == "text")


mode = "default"
pending = None
settings = {"model": "fast", "effort": "medium"}


def config_options():
    def option(id, name, category, values):
        return {"id": id, "name": name, "category": category, "type": "select",
                "currentValue": settings[id],
                "options": [{"value": v, "name": v.capitalize()} for v in values]}
    return [option("model", "Model", "model", ["fast", "deep", "broken"]),
            option("effort", "Effort", "thought_level", ["low", "medium", "high"])]
logged_in = False


def origin(kind):
    update("s1", {"sessionUpdate": "usage_update", "used": 1, "size": 1000000,
                  "_meta": {"_claude/origin": {"kind": kind}}})


def end_turn(ident, text):
    update("s1", {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}})
    origin("human")
    send({"jsonrpc": "2.0", "id": ident, "result": {"stopReason": "end_turn"}})


def run_helper(ident):
    agent = {"claudeCode": {"toolName": "Agent"}}
    update("s1", {"sessionUpdate": "tool_call", "toolCallId": "task1", "title": "Task",
                  "kind": "think", "status": "pending", "rawInput": {}, "_meta": agent})
    update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "task1", "_meta": agent,
                  "rawInput": {"description": "Look around", "prompt": "Read a.md"}})
    child = {"claudeCode": {"toolName": "Read", "parentToolUseId": "task1"}}
    update("s1", {"sessionUpdate": "tool_call", "toolCallId": "r1", "title": "Read a.md", "kind": "read",
                  "status": "pending", "rawInput": {"file_path": "/a.md"}, "_meta": child})
    update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "r1", "status": "completed",
                  "rawOutput": "contents of a", "_meta": child})
    back = {"claudeCode": {"toolName": "SubagentHandback", "parentToolUseId": "task1"}}
    update("s1", {"sessionUpdate": "tool_call", "toolCallId": "h1", "title": "SubagentHandback",
                  "kind": "other", "status": "pending", "rawInput": {"message": "a.md is fine"}, "_meta": back})
    update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "task1", "status": "completed",
                  "rawOutput": "The report was delivered to you.", "_meta": agent})
    end_turn(ident, "The helper said it is fine.")


def run_background_helper(ident):
    agent = {"claudeCode": {"toolName": "Agent"}}
    update("s1", {"sessionUpdate": "tool_call", "toolCallId": "bg1", "title": "Task",
                  "kind": "think", "status": "pending", "rawInput": {}, "_meta": agent})
    update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "bg1", "_meta": agent,
                  "rawInput": {"description": "Watch", "prompt": "Wait"}})
    # The adapter does not say it runs in the background until the call returns.
    time.sleep(0.4)
    update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "bg1", "status": "completed",
                  "rawOutput": [{"type": "text", "text": "Async agent launched successfully.\nagentId: abc123 (internal)"}],
                  "_meta": agent})
    end_turn(ident, "Launched.")


def ask_questions():
    options = lambda *names: [{"const": n, "title": n} for n in names]
    asked = {"claudeCode": {"toolName": "AskUserQuestion"}}
    update("s1", {"sessionUpdate": "tool_call", "toolCallId": "q1", "title": "AskUserQuestion",
                  "kind": "other", "status": "pending", "_meta": asked, "rawInput": {"questions": [
                      {"header": "Color", "question": "Which color?", "multiSelect": False,
                       "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}]},
                      {"header": "Extras", "question": "Which extras?", "multiSelect": True,
                       "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]}})
    send({"jsonrpc": "2.0", "id": 901, "method": "elicitation/create", "params": {
        "mode": "form", "sessionId": "s1", "message": "Please answer the following questions.",
        "requestedSchema": {"type": "object", "properties": {
            "question_0": {"type": "string", "title": "Color", "description": "Which color?",
                           "oneOf": options("Red", "Blue")},
            "question_0_custom": {"type": "string", "title": "Other"},
            "question_1": {"type": "array", "title": "Extras", "description": "Which extras?",
                           "items": {"anyOf": options("A", "B")}},
            "question_1_custom": {"type": "string", "title": "Other"}}}}})


for line in sys.stdin:
    message = json.loads(line)
    method, ident = message.get("method"), message.get("id")
    if method == "initialize":
        result = {"protocolVersion": 1, "agentCapabilities": {"loadSession": True}}
        if os.environ.get("ACP_NEED_LOGIN"):
            result["authMethods"] = [
                {"id": "browser", "name": "Login in a browser"},
                {"type": "env_var", "id": "key", "name": "Use FAKE_KEY", "vars": [{"name": "FAKE_KEY"}]}]
        send({"jsonrpc": "2.0", "id": ident, "result": result})
    elif method == "authenticate":
        if os.environ.get("FAKE_KEY"):
            logged_in = True
            send({"jsonrpc": "2.0", "id": ident, "result": {}})
        else:
            send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32602, "message": "FAKE_KEY is not set"}})
    elif method == "session/new" and os.environ.get("ACP_NEED_LOGIN") and not logged_in:
        send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32000, "message": "Authentication required"}})
    elif method == "session/new":
        send({"jsonrpc": "2.0", "id": ident, "result": {"sessionId": "s1", "configOptions": config_options(), "modes": {
            "currentModeId": mode,
            "availableModes": [
                {"id": "default", "name": "Manual", "description": "Ask before acting"},
                {"id": "bypassPermissions", "name": "Bypass", "description": "Never ask"}]}}})
    elif method == "session/set_config_option":
        params = message["params"]
        if params["value"] == "broken":
            send({"jsonrpc": "2.0", "id": ident, "error": {
                "code": -32603, "message": "Internal error",
                "data": json.dumps({"error": {"message": "The model is not available"}})}})
        else:
            settings[params["configId"]] = params["value"]
            send({"jsonrpc": "2.0", "id": ident, "result": {"configOptions": config_options()}})
    elif method == "session/set_mode":
        mode = message["params"]["modeId"]
        update("s1", {"sessionUpdate": "current_mode_update", "currentModeId": mode})
        send({"jsonrpc": "2.0", "id": ident, "result": {}})
    elif method == "session/prompt":
        text = prompt_text(message["params"])
        if "crash now" in text:
            sys.stderr.write("the agent crashed\n")
            sys.exit(5)
        if "background answer" in text:
            end_turn(ident, "Started. ")
            # Later, with no message to answer: a background command ended and
            # the agent went on by itself.
            time.sleep(0.5)
            update("s1", {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Late "}})
            time.sleep(0.8)
            update("s1", {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "news."}})
            origin("task-notification")
            continue
        if "finish background" in text:
            back = {"claudeCode": {"toolName": "SubagentHandback", "parentToolUseId": "bg1"}}
            update("s1", {"sessionUpdate": "tool_call", "toolCallId": "bgh", "title": "SubagentHandback",
                          "kind": "other", "status": "pending", "rawInput": {"message": "Background done"}, "_meta": back})
            end_turn(ident, "It finished.")
            continue
        if "background command" in text:
            bash = {"claudeCode": {"toolName": "Bash"}}
            update("s1", {"sessionUpdate": "tool_call", "toolCallId": "bc1", "title": "Terminal", "kind": "execute",
                          "status": "pending", "rawInput": {"command": "sleep 60", "description": "Wait a minute",
                                                              "run_in_background": True}, "_meta": bash})
            update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "bc1", "status": "completed",
                          "rawOutput": "Command running in background with ID: b1. Output is being written to: /tmp/b1.output. You will be notified when it completes.",
                          "_meta": bash})
            end_turn(ident, "Started.")
            continue
        if "SendMessage" in text:
            end_turn(ident, "Relayed: " + text)
            continue
        if "background helper" in text:
            run_background_helper(ident)
            continue
        if "run helper" in text:
            run_helper(ident)
            continue
        if "ask me" in text:
            ask_questions()
            pending = (ident, text)
            continue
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
                      "_meta": {"_claude/model": "Test model", "_claude/rateLimit": {"unifiedWindows": {"five_hour": {"utilization": 0.05}}}}})
        pending = (ident, text)
    elif ident == 901 and "result" in message:
        update("s1", {"sessionUpdate": "tool_call_update", "toolCallId": "q1", "status": "completed",
                      "rawOutput": 'User has answered your questions: "Which color?"="Blue", "Which extras?"="A".'})
        end_turn(pending[0], "Answers: " + json.dumps(message["result"], sort_keys=True))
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
