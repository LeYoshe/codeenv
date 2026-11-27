#!/usr/bin/env python3
"""A scripted stand-in for a coding agent, used only to record the demo.

It reads one request from the terminal, then talks to the model API at
ANTHROPIC_BASE_URL like an agent would: it sends the conversation, runs the
tools the model asks for (Read, Edit, Bash) and sends the results back. In the
demo the model is a local script, so no account or network is needed.
"""
import json
import os
import re
import subprocess
import sys
import urllib.request

TOOLS = [{"name": "Read"}, {"name": "Edit"}, {"name": "Bash"}]


def ask(messages):
    request = urllib.request.Request(
        os.environ["ANTHROPIC_BASE_URL"] + "/v1/messages",
        data=json.dumps({"model": "demo", "stream": True, "tools": TOOLS, "messages": messages}).encode(),
        headers={"content-type": "application/json", "x-api-key": "demo"},
    )
    blocks = {}
    with urllib.request.urlopen(request) as response:
        for line in response:
            line = line.decode().strip()
            if not line.startswith("data:"):
                continue
            event = json.loads(line[5:])
            kind = event.get("type")
            if kind == "content_block_start":
                blocks[event["index"]] = dict(event["content_block"], json="")
            elif kind == "content_block_delta":
                block, delta = blocks[event["index"]], event["delta"]
                block["text"] = block.get("text", "") + delta.get("text", "")
                block["json"] += delta.get("partial_json", "")
    content = []
    for index in sorted(blocks):
        block = blocks[index]
        if block["type"] == "text":
            content.append({"type": "text", "text": block["text"]})
        else:
            content.append({"type": "tool_use", "id": block["id"], "name": block["name"], "input": json.loads(block["json"] or "{}")})
    return content


def run(tool):
    arguments = tool["input"]
    if tool["name"] == "Read":
        with open(arguments["file_path"]) as source:
            return source.read()
    if tool["name"] == "Edit":
        with open(arguments["file_path"]) as source:
            text = source.read()
        with open(arguments["file_path"], "w") as target:
            target.write(text.replace(arguments["old_string"], arguments["new_string"], 1))
        return "The file was updated."
    done = subprocess.run(arguments["command"], shell=True, capture_output=True, text=True)
    return done.stdout + done.stderr


print("demo agent ready. Type a request in the chat.", flush=True)
request = re.sub(r"\x1b\[20[01]~", "", input("> ")).strip()
messages = [{"role": "user", "content": [{"type": "text", "text": request}]}]
while True:
    content = ask(messages)
    messages.append({"role": "assistant", "content": content})
    for block in content:
        if block["type"] == "text":
            print(block["text"], flush=True)
    tools = [block for block in content if block["type"] == "tool_use"]
    if not tools:
        break
    results = []
    for tool in tools:
        print(f"[{tool['name']}]", flush=True)
        results.append({"type": "tool_result", "tool_use_id": tool["id"], "content": run(tool)})
    messages.append({"role": "user", "content": results})
sys.stdout.write("done\n")
sys.stdout.flush()
input()
