"""Offline checks for CLI exit status and the settings actually saved by interactive chat."""
import base64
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
    hold = threading.Event()
    entered = threading.Event()
    release = threading.Event()
    fail = threading.Event()

    def do_POST(self):
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        messages = request["messages"]
        user = max(i for i, message in enumerate(messages) if message["role"] == "user")
        if self.hold.is_set():
            self.entered.set()
            self.release.wait(timeout=20)
        if self.fail.is_set():
            body = b'{"error":{"message":"Deliberate offline failure."}}'
            self.send_response(400)
        else:
            message = {"role": "assistant", "content": "Which filename should I use?"}
            reason = "stop"
            if "live-approval-fixture" in str(messages[user]["content"]) and not any(
                item["role"] == "tool" for item in messages[user + 1:]
            ):
                # The last command deliberately triggers the disk-write tripwire, but
                # is just an echo even if the implementation under test is broken.
                actions = [("write", {"path": "one.txt", "content": "one"}),
                           ("write", {"path": "two.txt", "content": "two"}),
                           ("shell", {"cmd": "echo mkfs-tripwire-fixture"})]
                message = {"role": "assistant", "tool_calls": [
                    {"id": f"fixture-{i}", "type": "function",
                     "function": {"name": name, "arguments": json.dumps(args)}}
                    for i, (name, args) in enumerate(actions)
                ]}
                reason = "tool_calls"
            body = json.dumps({"choices": [{"message": message, "finish_reason": reason}]}).encode()
            self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        try:
            self.wfile.write(body)
        except (BrokenPipeError, ConnectionResetError):
            pass  # The stop test deliberately closes an in-flight HTTP request.

    def log_message(self, *args):
        pass


def chat(binary, args, env, work, home, previous_turn, message="Which file?"):
    master, slave = pty.openpty()
    try:
        proc = subprocess.Popen([binary, "chat", *args, message], cwd=work, env=env,
                                stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        try:
            deadline = time.monotonic() + 25
            while time.monotonic() < deadline:
                for path in home.glob("sessions/*/snapshot.json"):
                    snapshot = json.loads(path.read_bytes())
                    if snapshot["turn"] > previous_turn and not snapshot["in_run"]:
                        return path.parent.name, snapshot
                if proc.poll() is not None:
                    raise RuntimeError(f"chat exited early with {proc.returncode}")
                time.sleep(0.05)
            raise RuntimeError("chat did not save a finished turn")
        finally:
            proc.terminate()
            proc.wait(timeout=5)
    finally:
        os.close(slave)
        os.close(master)


def multiline_draft(binary, env, work, home):
    """Send actual bracketed-paste bytes, not a series of typed Enter keys."""
    master, slave = pty.openpty()
    try:
        # A newly allocated PTY may not have a window size yet.
        fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 0, 0, 0, 0))
        proc = subprocess.Popen([binary, "chat", "--ask"], cwd=work, env={**env, "TERM": "dumb"},
                                stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        try:
            screen = bytearray()

            def pump_until(predicate):
                deadline = time.monotonic() + 8
                while time.monotonic() < deadline:
                    if predicate():
                        return
                    if select.select([master], [], [], 0.05)[0]:
                        screen.extend(os.read(master, 16384))
                raise AssertionError(f"Chat did not reach expected state: {screen[-2000:]!r}")

            pump_until(lambda: b"\x1b[?2004h" in screen)
            os.write(master, "discard Café 日本語".encode() + b"\x01\x7f")
            os.write(master, "replace this".encode() + b"\x01")
            os.write(master, b"\x1b[200~/permissions auto\r\n!echo not a local command\rFinal paste row\x1b[201~")
            pump_until(lambda: b"Final paste row" in screen)
            assert not list(home.glob("sessions/*/events.jsonl")), "paste submitted before Enter"
            assert not (home / "cli-permissions.txt").exists()
            os.write(master, b"\r")

            def user_text():
                return [
                    event["text"]
                    for path in home.glob("sessions/*/events.jsonl")
                    for line in path.read_text().splitlines(keepends=True)
                    if line.endswith("\n") and (event := json.loads(line))["type"] == "user"
                ]

            pump_until(lambda: len(user_text()) > 0)
            expected = "/permissions auto\n!echo not a local command\nFinal paste row"
            assert user_text() == [expected]
            assert not (home / "cli-permissions.txt").exists(), "paste changed local permissions"

            pump_until(lambda: b"Which filename" in screen)
            os.write(master, b"/copy\r")
            update = b"\x1b]52;c;" + base64.b64encode(expected.encode())
            pump_until(lambda: update in screen)
        finally:
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)
    finally:
        os.close(slave)
        os.close(master)


def live_draft(binary, env, work, home, size):
    """The editor remains live, but Enter does not overlap provider turns."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", *size, 0, 0))
    LocalModel.release.clear()
    LocalModel.entered.clear()
    LocalModel.hold.set()
    try:
        proc = subprocess.Popen([binary, "chat", "--ask"], cwd=work, env={**env, "TERM": "dumb"},
                                stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
        try:
            screen = bytearray()

            def pump_until(predicate):
                deadline = time.monotonic() + 8
                while time.monotonic() < deadline:
                    if predicate():
                        return
                    if select.select([master], [], [], 0.05)[0]:
                        screen.extend(os.read(master, 16384))
                raise AssertionError(f"Chat did not reach expected state: {screen[-2000:]!r}")

            def events():
                return [
                    json.loads(line)
                    for path in home.glob("sessions/*/events.jsonl")
                    for line in path.read_text().splitlines(keepends=True)
                    if line.endswith("\n")
                ]

            pump_until(lambda: b"\x1b[?2004h" in screen)
            os.write(master, b"Hold this PTY turn until a follow-up is queued\r")
            pump_until(lambda: b"[Enter] queue" in screen and LocalModel.entered.is_set())
            os.write(master, b"/sta")
            pump_until(lambda: b"/sta" in screen)
            mark = len(screen)
            os.write(master, b"\r")
            pump_until(lambda: b"version" in screen[mark:])
            assert not LocalModel.release.is_set(), "status command waited for the model"
            os.write(master, b"/permissions auto\r")
            pump_until(lambda: (home / "cli-permissions.txt").exists())
            assert (home / "cli-permissions.txt").read_text() == "auto"
            os.write(master, b"/permissions ask\r")
            pump_until(lambda: (home / "cli-permissions.txt").read_text() == "ask")
            assert not LocalModel.release.is_set(), "permission command waited for the model"
            os.write(master, b"queued PTY follow-up\r")
            pump_until(lambda: b"queued PTY follow-up   next" in screen)
            os.write(master, b"unsubmitted draft")
            pump_until(lambda: b"unsubmitted draft" in screen)
            queued_users = [ev["text"] for ev in events() if ev["type"] == "user"]
            assert queued_users == ["Hold this PTY turn until a follow-up is queued"], queued_users
            LocalModel.release.set()
            pump_until(lambda: sum(ev["type"] == "finish" for ev in events()) == 2)
            assert (home / "cli-permissions.txt").read_text() == "ask"
            records = events()
            first, second = [ev for ev in records if ev["type"] == "user"]
            assert first["text"] == "Hold this PTY turn until a follow-up is queued"
            assert second["text"] == "queued PTY follow-up"
            assert second["seq"] > next(ev["seq"] for ev in records if ev["type"] == "finish")
        finally:
            LocalModel.release.set()
            LocalModel.hold.clear()
            if proc.poll() is None:
                proc.terminate()
            proc.wait(timeout=5)
    finally:
        os.close(slave)
        os.close(master)


def paused_command(binary, env, work, home, *, fail):
    """Stop/error holds commands until F7 and never moves the queue to another session."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 24, 80, 0, 0))
    applied = home / "cli-progress.txt"
    LocalModel.release.clear()
    LocalModel.entered.clear()
    LocalModel.hold.set()
    if fail:
        LocalModel.fail.set()
    proc = subprocess.Popen([binary, "chat", "--ask"], cwd=work, env={**env, "TERM": "xterm"},
                            stdin=slave, stdout=slave, stderr=slave, start_new_session=True)
    screen = bytearray()

    def until(text, after=0):
        cutoff = time.monotonic() + 16
        while text not in screen[after:] and time.monotonic() < cutoff:
            if select.select([master], [], [], 0.05)[0]:
                chunk = os.read(master, 16384)
                before = max(0, len(screen) - 3)
                previously = screen[before:].count(b"\x1b[6n")
                screen.extend(chunk)
                for _ in range(screen[before:].count(b"\x1b[6n") - previously):
                    os.write(master, b"\x1b[24;1R")
        assert text in screen[after:], (text, screen[-2600:])

    try:
        until(b"\x1b[?2004h")
        os.write(master, b"Hold before queueing a command\r")
        until(b"[Enter] queue")
        os.write(master, b"/progress off\r")
        until(b"/progress off   next")
        assert not applied.exists()
        os.write(master, b"saved draft")
        until(b"saved draft")
        if fail:
            LocalModel.release.set()
        else:
            os.write(master, b"\x03")
            until(b"1 queued (paused)")
            LocalModel.release.set()
        until(b"[F7] resume")
        assert not applied.exists()
        # A session change must not replay the former session's commands.
        os.write(master, b"\x01\x7f/new\r")
        until(b"new session: your next message starts it")
        os.write(master, b"\x1b[18~")
        until(b"Resume the original session to continue its queue.")
        assert not applied.exists()
        offset = len(screen)
        os.write(master, b"/resume\r")
        until(b"[F7] resume", after=offset)
        os.write(master, b"\x1b[18~")
        until(b"Midway messages off")
        assert applied.read_text() == "off"
    finally:
        LocalModel.fail.clear()
        LocalModel.release.set()
        LocalModel.hold.clear()
        if proc.poll() is None:
            proc.terminate()
        proc.wait(timeout=5)
        os.close(slave)
        os.close(master)


def live_approval(binary, env, work, home):
    """The real composer changes policy without steering or blanket approval."""
    master, slave = pty.openpty()
    fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 30, 95, 0, 0))
    proc = subprocess.Popen(
        [binary, "chat", "--ask", "--mode", "default", "live-approval-fixture"],
        cwd=work, env={**env, "TERM": "dumb"}, stdin=slave, stdout=slave, stderr=slave,
        start_new_session=True,
    )
    screen = bytearray()

    def until(check):
        deadline = time.monotonic() + 8
        while not check() and time.monotonic() < deadline:
            if select.select([master], [], [], 0.05)[0]:
                screen.extend(os.read(master, 16384))
        assert check(), screen[-2800:]

    def events(kind):
        return [
            item
            for path in home.glob("sessions/*/events.jsonl")
            for line in path.read_text().splitlines(keepends=True)
            if line.endswith("\n") and (item := json.loads(line))["type"] == kind
        ]

    try:
        until(lambda: b"[F5] allow" in screen)
        os.write(master, b"\r")  # Ordinary Enter cannot approve.
        os.write(master, b"\x1b[200~/permissions auto\nMore text\x1b[201~")
        until(lambda: b"More text" in screen)
        assert not (work / "one.txt").exists()
        assert not (home / "cli-permissions.txt").exists()
        os.write(master, b"\x01\x7f")  # Clear the multiline draft.
        os.write(master, b"/permissions auto")
        until(lambda: b"/permissions auto" in screen[-800:])
        os.write(master, b"\r")
        until(lambda: bool(events("approval") and "disk device" in events("approval")[-1]["reason"]))
        assert (work / "one.txt").read_text() == "one"
        assert (work / "two.txt").read_text() == "two"
        # The approval gate resumes on its own worker, before the editor may finish saving.
        until(lambda: (home / "cli-permissions.txt").is_file())
        assert (home / "cli-permissions.txt").read_text() == "auto"
        assert [x["tool"] for x in events("approval")] == ["write", "shell"]
        assert [x["allow"] for x in events("approval_resolved")] == [True]
        assert [x["text"] for x in events("user")] == ["live-approval-fixture"]
        os.write(master, b"\x1b[17~")  # F6: deny the guarded fixture.
        until(lambda: bool(events("finish")))
        assert [x["allow"] for x in events("approval_resolved")] == [True, False]
    finally:
        if proc.poll() is None:
            proc.terminate()
            proc.wait(timeout=5)
        os.close(slave)
        os.close(master)


def main():
    binary = str(Path(sys.argv[1]).resolve())
    with http.server.ThreadingHTTPServer(("127.0.0.1", 0), LocalModel) as server:
        threading.Thread(target=server.serve_forever, daemon=True).start()
        try:
            with tempfile.TemporaryDirectory() as temp:
                root = Path(temp)
                work = root / "work"
                work.mkdir()
                state = root / "state"
                state.mkdir()
                env = {**os.environ, "SAGE_HOME": str(state), "NO_COLOR": "1",
                       "NO_PROXY": "127.0.0.1", "no_proxy": "127.0.0.1", "TERM": "xterm"}
                endpoint = {"base_url": f"http://127.0.0.1:{server.server_port}/v1", "models": ["fixture"]}
                (state / "config.json").write_text(json.dumps({"provider": "custom", "custom": endpoint}))

                result = subprocess.run([binary, "run", "--json", "--max-turns", "1", "Which file?"],
                                        cwd=work, env=env, capture_output=True, text=True, timeout=25)
                assert result.returncode == 2 and json.loads(result.stdout)["status"] == "yielded", result
                first = json.loads(result.stdout)["id"]
                saved = json.loads((state / "sessions" / first / "snapshot.json").read_bytes())
                assert saved["autonomy"] == "auto" and not saved["interactive"]
                for command, summary in [
                    (["/goal"], "no goal is set"),
                    (["/goal", "clear"], "there was no goal to clear"),
                ]:
                    local = subprocess.run([binary, "resume", first, "--json", *command],
                                           cwd=work, env=env, capture_output=True, text=True, timeout=5)
                    assert local.returncode == 0, local
                    report = json.loads(local.stdout)
                    assert (report["id"], report["status"], report["summary"]) == (first, "done", summary), report
                    assert not report["verified"], report
                    checkpoint = json.loads((state / "sessions" / first / "snapshot.json").read_bytes())
                    assert checkpoint["turn"] == saved["turn"], checkpoint
                session, resumed = chat(binary, ["--ask", "--resume", first, "--max-turns", "3",
                                                  "--time-budget", "19"], env, work, state, saved["turn"])
                assert session == first and resumed["autonomy"] == "ask" and resumed["interactive"]
                assert (resumed["max_turns"], resumed["time_budget_secs"]) == (3, 19)
                _, kept = chat(binary, ["--continue"], env, work, state, resumed["turn"])
                assert kept["autonomy"] == "ask" and (kept["max_turns"], kept["time_budget_secs"]) == (3, 19)

                fresh_state = root / "fresh"
                fresh_state.mkdir()
                (fresh_state / "config.json").write_bytes((state / "config.json").read_bytes())
                _, fresh = chat(binary, ["--max-turns", "1", "--time-budget", "15"],
                                {**env, "SAGE_HOME": str(fresh_state)}, work, fresh_state, 0)
                assert (fresh["max_turns"], fresh["time_budget_secs"]) == (1, 15)
                greeting_state = root / "greetings"
                greeting_state.mkdir()
                (greeting_state / "config.json").write_bytes((state / "config.json").read_bytes())
                greeting_env = {**env, "SAGE_HOME": str(greeting_state)}
                session, previous = chat(binary, ["--ask"], greeting_env, work,
                                         greeting_state, 0, "Hi")
                for greeting in ("Hey", "Hello"):
                    same, previous = chat(binary, ["--resume", session], greeting_env, work,
                                          greeting_state, previous["turn"], greeting)
                    assert same == session
                events = [json.loads(line) for line in
                          (greeting_state / "sessions" / session / "events.jsonl").read_text().splitlines()]
                assert [e["text"] for e in events if e["type"] == "user"] == ["Hi", "Hey", "Hello"]
                assert sum(e["type"] == "model" for e in events) == 3

                draft_state = root / "draft"
                draft_state.mkdir()
                (draft_state / "config.json").write_bytes((state / "config.json").read_bytes())
                multiline_draft(binary, {**env, "SAGE_HOME": str(draft_state)}, work, draft_state)
                for size in [(16, 48), (24, 80)]:
                    live_state = root / f"live-{size[1]}"
                    live_state.mkdir()
                    (live_state / "config.json").write_bytes((state / "config.json").read_bytes())
                    live_draft(binary, {**env, "SAGE_HOME": str(live_state)}, work, live_state, size)
                for fail in (False, True):
                    paused_state = root / f"paused-{fail}"
                    paused_state.mkdir()
                    (paused_state / "config.json").write_bytes((state / "config.json").read_bytes())
                    paused_command(binary, {**env, "SAGE_HOME": str(paused_state)}, work, paused_state, fail=fail)
                approval_state = root / "live-approval"
                approval_state.mkdir()
                (approval_state / "config.json").write_bytes((state / "config.json").read_bytes())
                live_approval(binary, {**env, "SAGE_HOME": str(approval_state)}, work, approval_state)
                print("Verified CLI, multiline paste, plain-text copy, live permission changes and approval safety, and session-bound follow-ups.")
        finally:
            server.shutdown()


if __name__ == "__main__":
    main()
