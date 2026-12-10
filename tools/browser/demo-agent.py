#!/usr/bin/env python3
"""A scripted stand-in for a coding agent, used only to record the demo.

It speaks ACP protocol 2 on stdin and stdout. For any request it reads
server.py, adds a docstring to greeting() and runs the tests, for real, and
says what it does as it goes. There is no model: no account or network.
"""
import json
import subprocess
import sys
import time

SESSION = "demo"
folder = "."
count = 0


def send(message):
    sys.stdout.write(json.dumps(message) + "\n")
    sys.stdout.flush()


def reply(ident, result):
    send({"jsonrpc": "2.0", "id": ident, "result": result})


def update(body):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": SESSION, "update": body}})


def say(text, message_id):
    for word in text.replace(" ", " \0").split("\0"):
        update({"sessionUpdate": "agent_message_chunk", "messageId": message_id,
                "content": {"type": "text", "text": word}})
        time.sleep(0.06)


def tool(name, kind, title, raw_input, output, error=False):
    global count
    count += 1
    base = {"sessionUpdate": "tool_call_update", "toolCallId": "t%d" % count, "name": name,
            "title": title, "kind": kind, "rawInput": raw_input}
    update({**base, "status": "in_progress"})
    time.sleep(0.8)
    update({**base, "status": "failed" if error else "completed", "rawOutput": output})


def work(path):
    say("I'll read server.py first. ", "m1")
    with open(path) as source:
        text = source.read()
    tool("Read", "read", path, {"file_path": path}, text)
    say("Now I will add a docstring to greeting(). ", "m2")
    old = 'def greeting(name="world"):\n    return'
    new = 'def greeting(name="world"):\n    """Return a friendly greeting for name."""\n    return'
    with open(path, "w") as target:
        target.write(text.replace(old, new, 1))
    tool("Edit", "edit", path, {"file_path": path, "old_string": old, "new_string": new}, "The file was updated.")
    say("Done. Running the tests to be sure. ", "m3")
    command = "python3 -m unittest -v"
    done = subprocess.run([sys.executable, "-m", "unittest", "-v"], capture_output=True, text=True, cwd=folder)
    output = done.stdout + done.stderr
    passed = done.returncode == 0 and "Ran 2 tests" in output
    tool("Bash", "execute", command, {"command": command}, output, error=not passed)
    say("`greeting()` now has a docstring, and both tests pass." if passed else "The tests did not pass; inspect their output.", "m4")


for line in sys.stdin:
    message = json.loads(line)
    method, ident = message.get("method"), message.get("id")
    if method == "initialize":
        reply(ident, {"protocolVersion": 2, "info": {"name": "demo-agent", "version": "1"},
                      "capabilities": {"session": {}}})
    elif method == "session/new":
        folder = message["params"]["cwd"]
        reply(ident, {"sessionId": SESSION, "configOptions": []})
    elif method == "session/prompt":
        reply(ident, {"messageId": "u1"})
        update({"sessionUpdate": "state_update", "state": "running", "background": []})
        work(folder.rstrip("/") + "/server.py")
        update({"sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn", "background": []})
    elif ident is not None and method:
        send({"jsonrpc": "2.0", "id": ident, "error": {"code": -32601, "message": "unknown method " + method}})
