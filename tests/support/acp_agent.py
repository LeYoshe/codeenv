"""A stand-in for an ACP agent of protocol 2, for tests: it speaks the protocol
over stdin and stdout and asks for permission before it "runs" a tool. A
message says what else it does: "run helper" starts a helper agent,
"background helper" one that goes on, "background command" a command that goes
on, "foreground server" a command that never returns, as Codex runs a server, "ask me" asks a form of questions, "crash now" ends the program."""
import base64
import json
import os
import threading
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


def update(body, session=None):
    send({"jsonrpc": "2.0", "method": "session/update",
          "params": {"sessionId": session or SESSION, "update": body}})


# The work that goes on after a turn, which every state of the agent lists.
BACKGROUND = []


def state(name, session=None, **more):
    # The commands of a helper are its own, not the ones the agent lists.
    update({"sessionUpdate": "state_update", "state": name,
            "background": [] if session else list(BACKGROUND), **more}, session)


def prompt_text(params):
    return " ".join(b.get("text", "") for b in params["prompt"] if b["type"] == "text")


mode = "default"
pending = None
logged_in = False
pending_login = None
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


USAGE = {"inputTokens": 4, "outputTokens": 116, "cachedReadTokens": 40721,
         "cachedWriteTokens": 13321, "totalTokens": 54162}


def say(text, message_id):
    update({"sessionUpdate": "agent_message_chunk", "messageId": message_id,
            "content": {"type": "text", "text": text}})


def end_turn(text):
    global message_count
    message_count += 1
    say(text, "a%d" % message_count)
    state("idle", stopReason="end_turn", usage=USAGE)


def burst(count):
    """A long conversation at once: `count` questions of the person, each answered."""
    for number in range(count):
        update({"sessionUpdate": "user_message_chunk", "messageId": "bq%d" % number,
                "content": {"type": "text", "text": "Question number %d" % number}})
        update({"sessionUpdate": "agent_message_chunk", "messageId": "ba%d" % number,
                "content": {"type": "text", "text": "Answer number %d. %s" % (number, "Some words of the answer. " * 10)}})
    end_turn("Burst done.")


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


def codex_helper():
    # Codex does not list its helpers as background work: they only report
    # themselves, and a state of their own.
    update({"sessionUpdate": "subagent_update", "sessionId": "cx1", "title": "Verify web"})
    update({"sessionUpdate": "subagent_update", "sessionId": "cx1", "capabilities": {"cancel": {}}})
    state("running", session="cx1")
    end_turn("Spawned.")


def finish_codex_helper():
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": "cx1", "update": {
        "sessionUpdate": "session_message", "senderSessionId": "cx1",
        "recipientSessionId": SESSION, "content": [{"type": "text", "text": "Server answers 200"}]}}})
    state("idle", session="cx1", stopReason="end_turn")
    end_turn("The helper is done.")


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


SERVERS = 0


def foreground_server():
    """A call that stays in progress: the agent only says, when its turn ends,
    that the command goes on in the background."""
    global SERVERS
    SERVERS += 1
    terminal, call = "server%d" % SERVERS, "srv%d" % SERVERS
    update({"sessionUpdate": "terminal_update", "terminalId": terminal,
            "command": "python3 -m http.server 800%d" % SERVERS})
    update({"sessionUpdate": "tool_call_update", "toolCallId": call, "name": "exec_command",
            "title": "python3 -m http.server 800%d" % SERVERS, "kind": "execute", "status": "in_progress",
            "rawInput": {"command": "python3 -m http.server 800%d" % SERVERS},
            "content": [{"type": "terminal", "terminalId": terminal}]})
    say("The server answers. ", "srv%d" % SERVERS)
    update({"sessionUpdate": "terminal_update", "terminalId": terminal,
            "command": "python3 -m http.server 800%d" % SERVERS, "capabilities": {"cancel": {}}})
    BACKGROUND.append({"type": "terminal", "terminalId": terminal})
    state("idle", stopReason="end_turn", usage=USAGE)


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
            "cost": {"amount": 0.0123, "currency": "USD"}})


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
                  "capabilities": {"session": {"delete": {}, "fork": {}}}}
        if not os.environ.get("ACP_NEED_LOGIN"):
            # A way the person can sign in later, as Codex has.
            result["authMethods"] = [{"methodId": "device", "type": "agent", "name": "Device code",
                                      "description": "Sign in on a page with a code"},
                                     {"methodId": "code", "type": "agent", "name": "Page and code",
                                      "description": "Sign in on a page, then give the code it shows"}]
        if os.environ.get("ACP_NEED_LOGIN"):
            result["authMethods"] = [
                {"id": "browser", "name": "Login in a browser"},
                {"type": "env_var", "id": "key", "name": "Use FAKE_KEY", "vars": [{"name": "FAKE_KEY"}]}]
        reply(ident, result)
    elif method == "auth/logout":
        reply(ident, {})
    elif method == "auth/login" and message["params"].get("methodId") == "device":
        # Signing in on a page: the agent asks the person to open it, and
        # answers the login once they have.
        pending_login = ident
        send({"jsonrpc": "2.0", "id": 950, "method": "elicitation/create", "params": {
            "mode": "url", "requestId": ident, "url": "https://auth.example.com/device",
            "message": "Sign in and enter this code: ABCD-1234", "elicitationId": "e1"}})
    elif method == "auth/login" and message["params"].get("methodId") == "code":
        # As Claude's adapter signs in: the page and the form for the code, at
        # once and both tied to the login request.
        pending_login = ident
        send({"jsonrpc": "2.0", "id": 960, "method": "elicitation/create", "params": {
            "mode": "url", "requestId": ident, "url": "https://auth.example.com/code",
            "message": "Sign in on this page. It shows a code: copy it.", "elicitationId": "e2"}})
        send({"jsonrpc": "2.0", "id": 961, "method": "elicitation/create", "params": {
            "mode": "form", "requestId": ident, "message": "Paste the code the page showed.",
            "requestedSchema": {"type": "object", "required": ["code"],
                                "properties": {"code": {"type": "string", "title": "Code"}}}}})
    elif method == "auth/login":
        login_method(ident)
    elif method == "session/new" and os.environ.get("ACP_NEED_LOGIN") and not logged_in:
        fail(ident, -32000, "Authentication required")
    elif method == "session/new":
        # As the real adapters do: the commands come with the answer.
        reply(ident, {"sessionId": SESSION, "configOptions": config_options(),
                      "availableCommands": [
            {"type": "command", "name": "plan", "description": "Turn plan mode on.", "input": None},
            {"type": "command", "name": "mcp", "description": "Show the MCP servers.",
             "input": {"type": "text", "hint": "[reconnect]"}},
            {"type": "command", "name": "compact", "description": "Summarize the conversation."}]})
    elif method == "session/list":
        if os.environ.get("CODEENV_TEST_SERVICE_SECRET"):
            fail(ident, -32603, "Service credentials reached the listing process")
            continue
        if os.environ.get("CODEENV_USER") != "dev@example.com" and os.environ.get("CODEENV_USER") != "test@example.com":
            fail(ident, -32603, "The listing is missing its session environment")
            continue
        # The conversations the agent keeps, one of another folder among them.
        cwd = message["params"].get("cwd", "")
        reply(ident, {"sessions": [
            {"sessionId": "past-2", "cwd": cwd, "title": "Another day", "updatedAt": "2026-01-01T10:00:00Z"},
            {"sessionId": "past-1", "cwd": cwd, "title": "Earlier work", "updatedAt": "2026-01-02T10:00:00Z"},
            {"sessionId": "other-1", "cwd": "/elsewhere", "title": "Not here", "updatedAt": "2026-01-03T10:00:00Z"}]})
    elif method == "session/fork":
        source = message["params"]["sessionId"]
        if not (source.startswith("past-") or source == "s1"):
            fail(ident, -32602, "No such conversation")
        else:
            reply(ident, {"sessionId": "fork-" + source, "configOptions": config_options()})
    elif method == "session/resume":
        target = message["params"]["sessionId"]
        if not (target.startswith(("past-", "fork-"))):
            fail(ident, -32602, "No such conversation")
        else:
            SESSION = target
            # The history comes first, then its end, then the answer.
            update({"sessionUpdate": "user_message", "messageId": "hist-u",
                    "content": [{"type": "text", "text": "Earlier question"}]})
            update({"sessionUpdate": "agent_message_chunk", "messageId": "hist-a",
                    "content": {"type": "text", "text": "Earlier answer"}})
            update({"sessionUpdate": "replay_complete"})
            state("idle")
            reply(ident, {"configOptions": config_options()})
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
        update({"sessionUpdate": "terminal_update",
                "terminalId": message["params"].get("terminalId", "term1"),
                "exitStatus": {"signal": "SIGTERM"}})
        reply(ident, {})
        BACKGROUND[:] = [e for e in BACKGROUND
                         if e.get("terminalId") != message["params"].get("terminalId", "term1")]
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
        elif "finish codex helper" in text:
            finish_codex_helper()
        elif "codex helper" in text:
            codex_helper()
        elif "stream a while" in text:
            for index in range(20):
                say("chunk %d " % index, "stream")
                time.sleep(0.15)
            state("idle", stopReason="end_turn")
        elif "long command" in text:
            command = "P=/home/dev/workspace/tableau/.venv/bin/python; $P axel.py 2>&1 | grep -v Fontconfig | grep -v 'warning' | grep -v 'deprecated' | head -40 && echo done-with-a-very-long-line-of-text-that-does-not-fit"
            update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id, "name": "Bash",
                    "title": "Rebuild and recheck", "kind": "execute", "status": "completed",
                    "rawInput": {"command": command, "description": "Rebuild and recheck"},
                    "rawOutput": "COLLISION shell      x side_inlay      1.1 mm3\ncollisions: 2"})
            end_turn("Checked.")
        elif text.startswith("burst "):
            burst(int(text.split()[1]))
        elif "huge output" in text:
            output = "".join("line %d of a very long output\n" % number for number in range(3000))
            update({"sessionUpdate": "tool_call_update", "toolCallId": tool_id, "name": "Bash",
                    "title": "Print everything", "kind": "execute", "status": "completed",
                    "rawInput": {"command": "cat everything.txt", "description": "Print everything"}, "rawOutput": output})
            end_turn("Printed.")
        elif "sign out" in text:
            send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {"state": "unauthenticated"}})
            end_turn("You are signed out.")
        elif "foreground server" in text:
            foreground_server()
        elif "background command" in text:
            background_command()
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
    elif ident == 950 and "result" in message:
        def finish(login=pending_login):
            reply(login, {})
            send({"jsonrpc": "2.0", "method": "elicitation/complete", "params": {"elicitationId": "e1"}})
            send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {
                "state": "authenticated", "accounts": [{"label": "Test account", "active": True}]}})
        # The person takes a while on the page: its code must stay in view.
        if os.environ.get("ACP_LOGIN_PAUSE"):
            threading.Timer(float(os.environ["ACP_LOGIN_PAUSE"]), finish).start()
        else:
            finish()
    elif ident == 960 and "result" in message:
        # Opening the page needs nothing more: the code is asked already.
        if message["result"].get("action") == "cancel" and pending_login is not None:
            fail(pending_login, -32800, "Request cancelled: Signing in was cancelled")
            pending_login = None
    elif ident == 961 and "result" in message:
        if pending_login is None:
            pass
        elif message["result"].get("content", {}).get("code") == "good":
            reply(pending_login, {})
            send({"jsonrpc": "2.0", "method": "elicitation/complete", "params": {"elicitationId": "e2"}})
            send({"jsonrpc": "2.0", "method": "auth/status_update", "params": {
                "state": "authenticated", "accounts": [{"label": "Test account", "active": True}]}})
            pending_login = None
        elif message["result"].get("action") == "cancel":
            fail(pending_login, -32800, "Request cancelled: Signing in was cancelled")
            pending_login = None
        else:
            fail(pending_login, -32603, "The code was refused")
            pending_login = None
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
        state("idle", stopReason="end_turn", usage=USAGE)
    elif ident is not None and method:
        fail(ident, -32601, "unknown method " + method)
