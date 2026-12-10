#!/usr/bin/env python3
"""Deterministic OpenAI-compatible provider for isolated acceptance tests.

Only the model is substituted: tests still use Jcode's HTTP client, tools,
transcripts, daemons, SSH transport and TUI. Optional file gates let a test
hold a real streamed turn while submitting /cloud, without timing sleeps.
"""
import json
import os
from pathlib import Path
import re
import sys
import threading
import time
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from cloud_acceptance_policy import native_catalog_model

LOG = os.environ.get("FAKE_LOG", "")
LABEL = os.environ.get("FAKE_LABEL", "model")
CONTROL = Path(os.environ["FAKE_CONTROL_DIR"]) if os.environ.get("FAKE_CONTROL_DIR") else None
LOCK = threading.Lock()


def text_of(message):
    content = message.get("content") or ""
    if isinstance(content, str):
        return content
    return "\n".join(part.get("text", "") for part in content if isinstance(part, dict))


class H(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_GET(self):
        body = json.dumps({"data": [{"id": native_catalog_model(), "object": "model"}]}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers.get("content-length", 0))) or b"{}")
        native = self.path.rstrip("/").endswith("/responses")
        msgs = req.get("input", []) if native else req.get("messages", [])
        if isinstance(msgs, str):
            msgs = [{"role": "user", "content": msgs}]
        msgs = [dict(m, role="tool", content=m.get("output", ""))
                if m.get("type") == "function_call_output" else m for m in msgs]
        with LOCK, open(LOG, "a") as log:
            log.write(json.dumps({"label": LABEL, "messages": msgs, "agent": bool(req.get("tools")),
                                  "time": time.time()}) + "\n")
        flat = json.dumps(msgs)
        seen_notice = "moved from" in flat and "to cloud host" in flat
        text = f"[{LABEL}] ack. saw_cloud_notice={seen_notice}"
        last_user = max((i for i, m in enumerate(msgs) if m.get("role") == "user"), default=-1)
        prompt = text_of(msgs[last_user]) if last_user >= 0 else ""
        has_tool_result = any(m.get("role") == "tool" for m in msgs[last_user + 1:])
        tool_calls = None
        if CONTROL and "[e2e:todo]" in prompt and not has_tool_result:
            # Go through the real tool executor, rather than mutating TUI state.
            tool_calls = [{"id": "call_acceptance_todo", "type": "function", "function": {
                "name": "todo", "arguments": json.dumps({
                    "intent": "Create an open task for the handoff acceptance test",
                    "todos": [{"id": "acceptance-open", "content": "Continue on cloud",
                               "status": "in_progress", "priority": "high", "confidence": "plausible"}],
                })}}]
        elif CONTROL and (match := re.search(r"\[e2e:hold:([a-z0-9_-]+)\]", prompt)):
            token = match.group(1)
            CONTROL.mkdir(parents=True, exist_ok=True)
            (CONTROL / (token + ".held")).write_text("provider request received\n")
            deadline = time.monotonic() + 90
            while not (CONTROL / (token + ".release")).exists():
                if time.monotonic() >= deadline:
                    self.send_error(504, "acceptance test did not release provider gate")
                    return
                time.sleep(0.05)
        if not req.get("stream"):
            message = {"role": "assistant", "content": None if tool_calls else text}
            if tool_calls:
                message["tool_calls"] = tool_calls
            result = {
                "id": "x", "object": "chat.completion", "model": "fake-model",
                "choices": [{"index": 0, "finish_reason": "tool_calls" if tool_calls else "stop",
                             "message": message}],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
            }
            if native:
                output = [{"type": "message", "role": "assistant", "content": [
                    {"type": "output_text", "text": text}]}]
                if tool_calls:
                    output = [{"type": "function_call", "id": "fc_todo",
                               "call_id": tool_calls[0]["id"], **tool_calls[0]["function"]}]
                result = {"id": "resp_acceptance", "status": "completed", "output": output,
                          "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}
            body = json.dumps(result).encode()
            self.send_response(200)
            self.send_header("content-type", "application/json")
            self.send_header("content-length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)
            return
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()

        def event(obj):
            self.wfile.write(b"data: " + json.dumps(obj).encode() + b"\n\n")
            self.wfile.flush()

        if native:
            if tool_calls:
                call = tool_calls[0]
                event({"type": "response.output_item.added", "output_index": 0,
                       "item": {"type": "function_call", "id": "fc_todo",
                                "call_id": call["id"], "name": call["function"]["name"],
                                "arguments": ""}})
                event({"type": "response.function_call_arguments.delta", "item_id": "fc_todo",
                       "delta": call["function"]["arguments"]})
                event({"type": "response.function_call_arguments.done", "item_id": "fc_todo",
                       "arguments": call["function"]["arguments"]})
            else:
                event({"type": "response.output_text.delta", "delta": text})
            event({"type": "response.completed", "response": {
                "id": "resp_acceptance", "status": "completed",
                "usage": {"input_tokens": 1, "output_tokens": 1, "total_tokens": 2}}})
            return

        delta = {"role": "assistant", "content": text}
        if tool_calls:
            delta = {"role": "assistant", "tool_calls": [dict(tool_calls[0], index=0)]}
        event({"id": "x", "object": "chat.completion.chunk", "model": "fake-model",
               "choices": [{"index": 0, "delta": delta}]})
        event({"id": "x", "object": "chat.completion.chunk", "model": "fake-model",
               "choices": [{"index": 0, "delta": {},
                            "finish_reason": "tool_calls" if tool_calls else "stop"}],
               "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}})
        self.wfile.write(b"data: [DONE]\n\n")
        self.wfile.flush()


if __name__ == "__main__":
    if not LOG:
        raise SystemExit("FAKE_LOG must name an isolated request log")
    server = ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), H)
    if os.environ.get("FAKE_PORT_FILE"):
        Path(os.environ["FAKE_PORT_FILE"]).write_text(str(server.server_port))
    server.serve_forever()
