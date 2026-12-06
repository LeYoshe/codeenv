"""A stand-in for an ACP agent of protocol 2, for tests: it speaks the protocol
over stdin and stdout and asks for permission before it "runs" a tool. A
message says what else it does: "run helper" starts a helper agent,
"background helper" one that goes on, "background command" a command that goes
on, "ask me" asks a form of questions, "crash now" ends the program."""
import base64
import json
import os
import sys
import time

SESSION = "s1"


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def reply(ident, result):
    send({"jsonrpc": "2.0", "id": ident, "result": result})


def fail(ident, code, message, data=None):
    error = {"code": code, "message": message}
    if data is not None:
        error["data"] = data
    send({"jsonrpc": "2.0", "id": ident, "error": error})


def update(body, session=SESSION):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session, "update": body}})


# The work that goes on after a turn, which every state of the agent lists.
BACKGROUND = []


def state(name, session=SESSION, **more):
    update({"sessionUpdate": "state_update", "state": name,
            "background": list(BACKGROUND), **more}, session)


def prompt_text(params):
    return " ".join(b.get("text", "") for b in params["prompt"] if b["type"] == "text")


mode = "default"
pending = None
logged_in = False
settings = {"mode": "default", "model": "fast", "effort": "medium"}
message_count = 0
# A tool call of a prompt has an id of its own, as with a real agent.
tool_id = "t0"


NAMES = {"default": "Manual", "bypassPermissions": "Bypass"}


def config_options():
    def option(id, name, category, values):
        return {"configId": id, "name": name, "category": category, "type": "select",
                "currentValue": settings[id],
                "options": [{"value": v, "name": NAMES.get(v, v.capitalize())} for v in values]}
    return [option("mode", "Mode", "mode", ["default", "bypassPermissions"]),
            option("model", "Model", "model", ["fast", "deep", "broken"]),
            option("effort", "Effort", "thought_level", ["low", "medium", "high"])]


def say(text, message_id):
    update({"sessionUpdate": "agent_message_chunk", "messageId": message_id,
            "content": {"type": "text", "text": text}})


def end_turn(text):
    global message_count
    message_count += 1
    say(text, "a%d" % message_count)
    state("idle", stopReason="end_turn")


def run_helper():
    update({"sessionUpdate": "subagent_update", "sessionId": "task1", "title": "Look around"})
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": SESSION, "update": {
        "sessionUpdate": "session_message", "senderSessionId": SESSION,
        "recipientSessionId": "task1", "content": [{"type": "text", "text": "Read a.md"}]}}})
    update({"sessionUpdate": "tool_call_update", "toolCallId": "r1", "name": "Read",
            "title": "Read a.md", "kind": "read", "status": "pending",
            "rawInput": {"file_path": "/a.md"}}, "task1")
    update({"sessionUpdate": "tool_call_update", "toolCallId": "r1", "status": "completed",
            "rawOutput": "contents of a"}, "task1")
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "task1", "update": {
        "sessionUpdate": "session_message", "senderSessionId": "task1",
        "recipientSessionId": SESSION, "content": [{"type": "text", "text": "a.md is fine"}]}}})
    state("idle", session="task1", stopReason="end_turn")
    end_turn("The helper said it is fine.")


def background_helper():
    update({"sessionUpdate": "subagent_update", "sessionId": "abc123", "title": "Watch",
            "capabilities": {"cancel": {}}})
    BACKGROUND.append({"type": "subagent", "sessionId": "abc123"})
    end_turn("Launched.")


def finish_background_helper():
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": SESSION, "update": {
        "sessionUpdate": "session_message", "senderSessionId": "abc123",
        "recipientSessionId": SESSION, "content": [{"type": "text", "text": "Background done"}]}}})
    state("idle", session="abc123", stopReason="end_turn")
    BACKGROUND[:] = [e for e in BACKGROUND if e["type"] != "subagent"]
    end_turn("It finished.")


def background_command():
    note = "Command running in background with ID: b1. You will be notified when it completes."
    update({"sessionUpdate": "terminal_update", "terminalId": "term1",
            "command": "sleep 60", "capabilities": {"cancel": {}}})
    update({"sessionUpdate": "terminal_update", "terminalId": "term1",
            "output": {"data": base64.b64encode(note.encode()).decode()}})
    update({"sessionUpdate": "tool_call_update", "toolCallId": "bc1", "name": "Bash",
            "title": "Wait a minute", "kind": "execute", "status": "completed",
            "rawInput": {"command": "sleep 60", "description": "Wait a minute",
                         "run_in_background": True},
            "content": [{"type": "terminal", "terminalId": "term1"}]})
    BACKGROUND.append({"type": "terminal", "terminalId": "term1"})
    end_turn("Started.")


def ask_questions():
    options = lambda *names: [{"const": n, "title": n} for n in names]
    update({"sessionUpdate": "tool_call_update", "toolCallId": "q1", "name": "AskUserQuestion",
            "title": "AskUserQuestion", "kind": "other", "status": "pending", "rawInput": {"questions": [
                {"header": "Color", "question": "Which color?", "multiSelect": False,
                 "options": [{"label": "Red", "description": ""}, {"label": "Blue", "description": ""}]},
                {"header": "Extras", "question": "Which extras?", "multiSelect": True,
                 "options": [{"label": "A", "description": ""}, {"label": "B", "description": ""}]}]}})
    state("requires_action")
    send({"jsonrpc": "2.0", "id": 901, "method": "elicitation/create", "params": {
        "mode": "form", "sessionId": SESSION, "message": "Please answer the following questions.",
        "requestedSchema": {"type": "object", "properties": {
            "question_0": {"type": "string", "title": "Color", "description": "Which color?",
                           "oneOf": options("Red", "Blue")},
            "question_0_custom": {"type": "string", "title": "Other"},
            "question_1": {"type": "array", "title": "Extras", "description": "Which extras?",
                           "items": {"anyOf": options("A", "B")}},
            "question_1_custom": {"type": "string", "title": "Other"}}}}})


def ask_permission():
    update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id, "name": "Bash",
            "title": "Terminal", "kind": "execute", "status": "pending", "rawInput": {}})
    state("requires_action")
    send({"jsonrpc": "2.0", "id": 900, "method": "session/request_permission", "params": {
        "sessionId": SESSION, "title": "echo hi",
        "subject": {"type": "tool_call", "toolCall": {
            "toolCallId": tool_id, "name": "Bash", "title": "echo hi", "kind": "execute",
            "rawInput": {"command": "echo hi"}}},
        "options": [{"optionId": "allow", "name": "Yes", "kind": "allow_once"},
                    {"optionId": "reject", "name": "No", "kind": "reject_once"}]}})
    update({"sessionUpdate": "usage_update", "used": 12400, "size": 1000000,
            "cost": {"amount": 0.0123, "currency": "USD"},
            "_meta": {"_claude/model": "Test model",
                      "_claude/rateLimit": {"unifiedWindows": {"five_hour": {"utilization": 0.05}}}}})


def login_method(ident):
    if os.environ.get("FAKE_KEY"):
        global logged_in
        logged_in = True
        reply(ident, {})
    else:
        fail(ident, -32602, "FAKE_KEY is not set")


for line in sys.stdin:
    message = json.loads(line)
    method, ident = message.get("method"), message.get("id")
    if method == "initialize":
        result = {"protocolVersion": 2, "info": {"name": "fake-claude-agent-acp", "version": "1"},
                  "capabilities": {}}
        if os.environ.get("ACP_NEED_LOGIN"):
            result["authMethods"] = [
                {"id": "browser", "name": "Login in a browser"},
                {"type": "env_var", "id": "key", "name": "Use FAKE_KEY", "vars": [{"name": "FAKE_KEY"}]}]
        reply(ident, result)
    elif method == "auth/login":
        login_method(ident)
    elif method == "session/new" and os.environ.get("ACP_NEED_LOGIN") and not logged_in:
        fail(ident, -32000, "Authentication required")
    elif method == "session/new":
        reply(ident, {"sessionId": SESSION, "configOptions": config_options()})
    elif method == "session/set_config_option":
        params = message["params"]
        if params["value"] == "broken":
            fail(ident, -32603, "Internal error",
                 json.dumps({"error": {"message": "The model is not available"}}))
        else:
            settings[params["configId"]] = params["value"]
            mode = settings["mode"]
            reply(ident, {"configOptions": config_options()})
    elif method == "terminal/cancel":
        update({"sessionUpdate": "terminal_update", "terminalId": "term1",
                "exitStatus": {"signal": "SIGTERM"}})
        reply(ident, {})
        BACKGROUND[:] = [e for e in BACKGROUND if e["type"] != "terminal"]
        state("idle")
    elif method == "session/cancel":
        state("idle", session=message["params"]["sessionId"], stopReason="cancelled")
    elif method == "session/prompt":
        text = prompt_text(message["params"])
        if "crash now" in text:
            sys.stderr.write("the agent crashed\n")
            sys.exit(5)
        tool_id = "t%d" % ident
        reply(ident, {"messageId": "m%d" % ident})
        update({"sessionUpdate": "user_message", "messageId": "m%d" % ident,
                "content": [{"type": "text", "text": text}]})
        state("running")
        if "background answer" in text:
            update({"sessionUpdate": "terminal_update", "terminalId": "term1",
                    "command": "sleep 1"})
            BACKGROUND.append({"type": "terminal", "terminalId": "term1"})
            end_turn("Started. ")
            # Later, with no message to answer: the command ended and the
            # agent went on by itself.
            time.sleep(0.5)
            state("running")
            say("Late ", "late")
            time.sleep(0.8)
            say("news.", "late")
            BACKGROUND.clear()
            state("idle", stopReason="end_turn")
        elif "finish background" in text:
            finish_background_helper()
        elif "background command" in text:
            background_command()
        elif "SendMessage" in text:
            end_turn("Relayed: " + text)
        elif "background helper" in text:
            background_helper()
        elif "run helper" in text:
            run_helper()
        elif "ask me" in text:
            ask_questions()
            pending = text
        else:
            say("You said: " + text + ". ", "you")
            if mode == "bypassPermissions":
                update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id, "name": "Bash",
                        "title": "echo hi", "kind": "execute", "status": "completed",
                        "rawInput": {"command": "echo hi"}, "rawOutput": "hi"})
                say("Permission: bypass", "perm")
                state("idle", stopReason="end_turn")
            else:
                ask_permission()
                pending = text
    elif ident == 901 and "result" in message:
        update({"sessionUpdate": "tool_call_update", "toolCallId": "q1", "status": "completed",
                "rawOutput": 'User has answered your questions: "Which color?"="Blue", "Which extras?"="A".'})
        state("running")
        end_turn("Answers: " + json.dumps(message["result"], sort_keys=True))
    elif ident == 900 and "result" in message:
        outcome = message["result"]["outcome"]
        chosen = outcome.get("optionId", outcome["outcome"])
        state("running")
        update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id,
                "status": "completed" if chosen == "allow" else "failed",
                "rawInput": {"command": "echo hi"}, "rawOutput": "hi"})
        say("Permission: " + chosen, "perm")
        state("idle", stopReason="end_turn")
    elif ident is not None and method:
        fail(ident, -32601, "unknown method " + method)
