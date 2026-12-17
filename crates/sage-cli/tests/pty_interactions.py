"""Offline POSIX PTY tests for the terminal editor and approval interaction."""
import errno
import fcntl
import http.server
import json
import os
from pathlib import Path
import pty
import select
import struct
import subprocess
import sys
import tempfile
import termios
import threading
import time


class LocalModel(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        wants_write = any(m["role"] == "user" and "approval-fixture" in str(m.get("content"))
                          for m in messages)
        after_tool = any(m["role"] == "tool" for m in messages)
        if wants_write and not after_tool:
            message = {"role": "assistant", "tool_calls": [{
                "id": "test_write", "type": "function",
                "function": {"name": "write", "arguments": json.dumps({
                    "path": "fixture.txt", "content": "fixture only\n",
                })},
            }]}
            reason = "tool_calls"
        else:
            message = {"role": "assistant", "content": "OFFLINE-REPLY"}
            reason = "stop"
        body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def log_message(self, *_):
        pass


class Terminal:
    def __init__(self, binary, root, port, args):
        state = root / "state"
        state.mkdir()
        (state / "config.json").write_text(json.dumps({
            "provider": "custom",
            "custom": {"base_url": f"http://127.0.0.1:{port}/v1", "models": ["fixture"]},
        }))
        self.master, self.slave = pty.openpty()
        self.resize(42, 100)
        self.proc = subprocess.Popen([binary, "chat", *args], cwd=root,
                                     stdin=self.slave, stdout=self.slave, stderr=self.slave,
                                     start_new_session=True, env={
                                         **os.environ, "SAGE_HOME": str(state), "TERM": "xterm",
                                         "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1",
                                     })
        self.output = bytearray()

    def resize(self, rows, columns):
        fcntl.ioctl(self.slave, termios.TIOCSWINSZ, struct.pack("HHHH", rows, columns, 0, 0))

    def wait_for(self, needle, after=0, timeout=12):
        data = needle.encode()
        deadline = time.monotonic() + timeout
        while data not in self.output[after:] and time.monotonic() < deadline:
            if select.select([self.master], [], [], 0.1)[0]:
                try:
                    self.output.extend(os.read(self.master, 65536))
                except OSError as error:
                    if error.errno != errno.EIO:
                        raise
                    break
        assert data in self.output[after:], (needle, self.output[-3000:])

    def send(self, data):
        os.write(self.master, data)

    def __enter__(self):
        return self

    def __exit__(self, *_):
        if self.proc.poll() is None:
            self.proc.terminate()
            self.proc.wait(timeout=5)
        os.close(self.slave)
        os.close(self.master)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), LocalModel) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                for name in ("approve", "expire", "cancel", "transcript"):
                    (root / name).mkdir()
                port = server.server_port
                with Terminal(binary, root / "approve", port,
                              ["--ask", "--mode", "default", "--time-budget", "15",
                               "approval-fixture please write the fixture"]) as chat:
                    chat.wait_for("allow?")
                    chat.send(b"y")
                    chat.wait_for("OFFLINE-REPLY")
                    assert (root / "approve" / "fixture.txt").read_text() == "fixture only\n"
                with Terminal(binary, root / "expire", port,
                              ["--ask", "--mode", "default", "--time-budget", "2",
                               "approval-fixture please write the fixture"]) as chat:
                    chat.wait_for("allow?")
                    chat.wait_for("resolved", timeout=8)
                    assert not (root / "expire" / "fixture.txt").exists()
                    old = len(chat.output)
                    chat.send(b"/status\r")
                    chat.wait_for("permissions", after=old)
                with Terminal(binary, root / "cancel", port,
                              ["--ask", "--mode", "default", "--time-budget", "15",
                               "approval-fixture please write the fixture"]) as chat:
                    chat.wait_for("allow?")
                    chat.send(b"\x03")
                    chat.wait_for("stopping")
                    chat.wait_for("Stopped")
                    assert not (root / "cancel" / "fixture.txt").exists()
                with Terminal(binary, root / "transcript", port,
                              ["--mode", "default", "Please give a simple reply"]) as chat:
                    chat.wait_for("OFFLINE-REPLY")
                    old = len(chat.output)
                    chat.send("review\u2003@missing".encode())
                    chat.wait_for("missing", after=old)
                    old = len(chat.output)
                    chat.send(b"\x0f")
                    chat.wait_for("Ctrl+O to close", after=old)
                    old = len(chat.output)
                    chat.send(b"\x0f")
                    chat.wait_for("Ctrl+O to open", after=old)
                    chat.wait_for("missing", after=old)
                print("Verified live approval, expiration, Unicode @completion, and inline Activity draft preservation.")
        finally:
            server.shutdown()


if __name__ == "__main__":
    main()
