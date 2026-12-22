"""Reads every case with python-dotenv and Docker Compose: `python read.py cases.json`.

Prints {loader: [variables of each case]}.
"""

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

from dotenv import load_dotenv

# Every function gets the names of the files, highest precedence first.


def python_dotenv(folder, files):
    for file in files:
        load_dotenv(folder / file)
    return dict(os.environ)


def compose(folder, files):
    service = {"image": "x", "env_file": [f"./{file}" for file in reversed(files)]}
    (folder / "compose.json").write_text(json.dumps({"services": {"a": service}}))
    # Otherwise it reads `.env` twice: for the compose file, and for the service.
    command = ["docker", "compose", "--env-file", "/dev/null", "-f", "compose.json"]
    command += ["config", "--format", "json"]
    done = subprocess.run(command, cwd=folder, capture_output=True, text=True)
    if done.returncode:
        return None
    values = json.loads(done.stdout)["services"]["a"].get("environment", {})
    return {name: value.replace("$$", "$") for name, value in values.items() if value is not None}


def main():
    cases = json.loads(Path(sys.argv[1]).read_text())
    base = {name: os.environ[name] for name in ("PATH", "HOME") if name in os.environ}
    found = {}
    for name, loader in {"python-dotenv": python_dotenv, "compose": compose}.items():
        found[name] = []
        for case in cases:
            with tempfile.TemporaryDirectory() as folder:
                for file, text in case["files"].items():
                    (Path(folder) / file).write_text(text)
                os.environ.clear()
                os.environ.update(base | case.get("shell", {}))
                found[name].append(loader(Path(folder), list(case["files"])))
    print(json.dumps(found))


main()
