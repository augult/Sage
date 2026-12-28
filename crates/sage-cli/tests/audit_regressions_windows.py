"""Run with python audit_regressions_windows.py path/to/sage.exe (pywinpty, pyte).
No model or real Sage home; one generic fake reply seeds the saved-session list.
"""
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import threading
import time
from http.server import ThreadingHTTPServer

from terminal_parity_windows import Fixture, Window


def submit(w, text):
    w.send(text)
    time.sleep(0.35)
    w.send("\r")


def main():
    exe = Path(sys.argv[1]).resolve()
    server = ThreadingHTTPServer(("127.0.0.1", 0), Fixture)
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        with tempfile.TemporaryDirectory() as td:
            box = Path(td)
            state = box / "state"
            state.mkdir()
            (state / "config.json").write_text(json.dumps({
                "provider": "custom", "custom": {
                    "base_url": f"http://127.0.0.1:{server.server_port}/v1", "models": ["fixture"]
                }}))
            folder = box / "sample"
            folder.mkdir()
            (folder / "example.txt").write_text("ordinary text")
            subprocess.run(["git", "init", "-q", str(box)], check=True)
            subprocess.run(["git", "-C", str(box), "add", "sample/example.txt"], check=True)
            (box / ".git/info/exclude").write_text("state/\n")
            for mono in (False, True):
                w = Window(exe, box, 104, server.server_port, no_color=mono)
                try:
                    w.has("sage ")
                    if not mono:
                        submit(w, "/diff")
                        w.has("sample/example.txt")
                        submit(w, "show this fixture")
                        w.has("FIXTURE-ANSWER")
                    submit(w, "/sessions")
                    w.has("\u2500 sessions")
                    w.key("Esc")
                    time.sleep(.2)
                    w.send(r"@sample\ExAm")
                    time.sleep(.2)
                    w.send("\t")  # Explicit menu open, including batched paste hosts.
                    w.wait(lambda rows: any("example.txt" in row and "sample\\" in row
                                            for row in rows), "Windows separator completion")
                finally:
                    w.close()
    finally:
        server.shutdown()
        server.server_close()


if __name__ == "__main__":
    main()
