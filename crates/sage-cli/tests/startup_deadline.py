"""Offline POSIX regression: a slow startup probe cannot outwait --time-budget.

Run with `python3 crates/sage-cli/tests/startup_deadline.py target/debug/sage`.
"""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

# Test only normal Sage run/JSON against a locally controlled, slow workspace probe.
binary = Path(sys.argv[1]).resolve()
with tempfile.TemporaryDirectory(prefix="sage-slow-probe-") as tmp:
    root = Path(tmp)
    (root / "bin").mkdir()
    (root / "state").mkdir()
    script = root / "bin" / "git"
    script.write_text('#!/bin/sh\nif [ "$1" = status ]; then exec sleep 2.5; fi\nexit 1\n')
    script.chmod(0o700)
    (root / "state" / "config.json").write_text(json.dumps({
        "provider": "custom",
        "custom": {"base_url": "http://127.0.0.1:9/v1", "models": ["fixture"]},
    }))
    env = {**os.environ, "PATH": f"{root / 'bin'}:{os.environ['PATH']}",
           "SAGE_HOME": str(root / "state"), "NO_PROXY": "127.0.0.1"}
    started = time.monotonic()
    p = subprocess.run([binary, "run", "--time-budget", "1", "--json", "Say hello"],
                       cwd=root, env=env, text=True, capture_output=True, timeout=9)
    elapsed = time.monotonic() - started
    data = json.loads(p.stdout)
    assert data["status"] == "budget", data
    assert data["stats"]["requests"] == 0, data
    assert 0.75 < elapsed < 1.9, (
        f"startup probe held run until {elapsed:.3f}s despite a 1s budget"
    )
    print(f"Verified one-second startup deadline in {elapsed:.3f}s without a provider request")
