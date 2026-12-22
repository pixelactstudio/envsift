"""EnvSift trace hook for Python.

``envsift trace`` puts the directory holding this file first on PYTHONPATH, so
Python imports it at startup as ``sitecustomize``. When ENVSIFT_TRACE_FILE is
set, it wraps ``os.environ`` and ``os.getenv`` to record which variables are
read, listed, set or deleted, and by whom (the app or an installed
distribution, with file and line), and it records ``.env*`` files opened for
reading (python-dotenv, django-environ, ``Path.read_text``). Events are JSON
lines appended to ENVSIFT_TRACE_FILE, with paths relative to
ENVSIFT_TRACE_ROOT. Values are never recorded.

What the standard library reads for its own needs (proxy settings, temp
folders) belongs to ``python``, and a subprocess started with ``os.environ`` is
a ``spawn``, not a listing by the code that started it.

A ``sitecustomize`` module that would have loaded without this one still runs.
Nothing here raises into the host program.
"""

import os
import sys

_TRACE_FILE_ENV = "ENVSIFT_TRACE_FILE"
_TRACE_ROOT_ENV = "ENVSIFT_TRACE_ROOT"
_HOOK_FILE = os.path.normcase(os.path.abspath(__file__))
_HOOK_DIR = os.path.dirname(_HOOK_FILE)
_MAX_DEPTH = 40

# Standard library modules that read the environment for their own needs.
_OWN_READS = frozenset(
    (
        "asyncio ctypes getpass gettext http importlib locale logging multiprocessing "
        "platform shutil site ssl subprocess sysconfig tempfile urllib uuid warnings "
        "webbrowser zoneinfo"
    ).split()
)
_OWN_FUNCTIONS = frozenset(
    (
        ("posixpath", "expanduser"),
        ("ntpath", "expanduser"),
        ("os", "get_exec_path"),
    )
)


def _install(trace_file):
    import atexit
    import builtins
    import io
    import json
    import re
    import threading
    import time
    from collections.abc import MutableMapping

    original_environ = os.environ
    original_open = builtins.open
    stdlib_dir = os.path.normcase(os.path.dirname(os.path.abspath(os.__file__)))
    root = os.path.realpath(original_environ.get(_TRACE_ROOT_ENV) or os.getcwd())
    assignment = re.compile(r"^\s*(?:export\s+)?([A-Za-z_][\w.-]*)\s*=(.*)$", re.ASCII)
    local = threading.local()
    seen = {}
    owners = {}
    state = {"fd": None, "packages": None, "listing": None}

    def write(events):
        if not events:
            return
        text = "".join(json.dumps(event, separators=(",", ":")) + "\n" for event in events)
        if state["fd"] is None:
            flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT
            flags |= getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_BINARY", 0)
            state["fd"] = os.open(trace_file, flags, 0o644)
        os.write(state["fd"], text.encode("utf-8"))

    def event(kind, name, caller, count):
        by, file, line = caller
        item = {"t": kind}
        if name is not None:
            item["var"] = name
        item["by"] = by
        if file is not None:
            item["file"] = file
        if line is not None:
            item["line"] = line
        item["runtime"] = "python"
        item["pid"] = os.getpid()
        item["ts"] = int(time.time() * 1000)
        if count > 1:
            item["n"] = count
        return item

    def distribution(parts):
        """The distribution that installed a file, given its path in site-packages."""
        name = parts[0].split(".")[0]
        if state["packages"] is None:
            try:
                from importlib.metadata import packages_distributions

                state["packages"] = packages_distributions()
            except Exception:
                state["packages"] = {}
        names = sorted(set(state["packages"].get(name) or ()))
        if len(names) < 2:
            return names[0] if names else name
        # A shared namespace such as `google` or `azure`: ask who owns this file.
        from importlib.metadata import files

        wanted = "/".join(parts).lower()
        for candidate in names:
            if any(str(path).lower() == wanted for path in files(candidate) or ()):
                return candidate
        return names[0]

    def compute_owner(filename):
        if not filename or filename.startswith("<frozen"):
            return None
        if filename.startswith("<"):
            return "app"
        path = os.path.normcase(os.path.abspath(filename))
        if path == _HOOK_FILE:
            return None
        parts = path.replace("\\", "/").split("/")
        for marker in ("site-packages", "dist-packages"):
            if marker in parts:
                index = len(parts) - 1 - parts[::-1].index(marker)
                return distribution(parts[index + 1 :]) if index + 1 < len(parts) else None
        if path.startswith(stdlib_dir + os.sep):
            return None
        return "app"

    def owner(filename):
        if filename not in owners:
            owners[filename] = compute_owner(filename)
        return owners[filename]

    def relative(filename):
        """Relative to the project root, or absolute when outside it."""
        if filename.startswith("<"):
            return None
        path = os.path.abspath(filename)
        try:
            inside = os.path.relpath(path, root)
        except ValueError:
            inside = os.pardir
        if inside == os.pardir or inside.startswith(os.pardir + os.sep):
            return path.replace(os.sep, "/")
        return inside.replace(os.sep, "/")

    def stdlib_module(filename):
        """The top standard library module of a frame, or None for other code."""
        if filename.startswith("<frozen "):
            return filename[len("<frozen ") : -1].split(".")[0]
        path = os.path.normcase(os.path.abspath(filename))
        if not path.startswith(stdlib_dir + os.sep):
            return None
        top = path[len(stdlib_dir) + 1 :].split(os.sep)[0]
        return top[:-3] if top.endswith(".py") else top

    def find_caller():
        """The code that touched the environment, as (by, file, line).

        Also the standard library frame that did the access itself, as
        (module, function, line), and whether ``subprocess`` was on the way.
        """
        frame = sys._getframe(1)
        direct = None
        spawn = False
        for _ in range(_MAX_DEPTH):
            if frame is None:
                break
            code = frame.f_code
            by = owner(code.co_filename)
            if by is not None:
                caller = (by, relative(code.co_filename), frame.f_lineno)
                return caller, direct, spawn
            module = stdlib_module(code.co_filename)
            if module is not None:
                direct = direct or (module, code.co_name, frame.f_lineno)
                spawn = spawn or module == "subprocess"
            frame = frame.f_back
        return ("python", None, None), direct, spawn

    def reads_for_itself(direct):
        if direct is None:
            return False
        return direct[0] in _OWN_READS or direct[:2] in _OWN_FUNCTIONS

    def guarded(action):
        if getattr(local, "busy", False):
            return
        local.busy = True
        try:
            action()
        except Exception:
            pass
        finally:
            local.busy = False

    def record(kind, name=None):
        if name is not None and not isinstance(name, str):
            return

        def action():
            caller, direct, spawn = find_caller()
            what = kind
            if kind == "enumerate" and spawn:
                what = "spawn"
            elif reads_for_itself(direct):
                caller = ("python", None, None)
            # `dict(os.environ)` reads every name right after listing them, on the same line.
            site = (caller, direct)
            if what == "read" and site == state["listing"]:
                return
            if what in ("enumerate", "spawn"):
                state["listing"] = site
            key = (what, name, caller[0])
            entry = seen.get(key)
            if entry is not None:
                entry[0] += 1
                return
            seen[key] = [0, caller]
            write([event(what, name, caller, 1)])

        guarded(action)

    def flush():
        def action():
            events = []
            for (kind, name, _), entry in seen.items():
                if entry[0] > 0:
                    events.append(event(kind, name, entry[1], entry[0]))
                    entry[0] = 0
            write(events)

        guarded(action)

    def reset_after_fork():
        for entry in seen.values():
            entry[0] = 0

    def env_file_keys(text):
        keys = []
        open_quote = None
        for line in text.splitlines():
            if open_quote is not None:
                if open_quote in line:
                    open_quote = None
                continue
            match = assignment.match(line)
            if match is None:
                continue
            if match.group(1) not in keys:
                keys.append(match.group(1))
            value = match.group(2).lstrip()
            if value[:1] in ('"', "'", "`") and value[0] not in value[1:]:
                open_quote = value[0]
        return keys

    def note_load(file, mode):
        if isinstance(file, int) or not isinstance(mode, str):
            return
        if any(flag in mode for flag in "wax+"):
            return
        path = os.fsdecode(os.fspath(file))
        if not os.path.basename(path).startswith(".env"):
            return

        def action():
            caller = find_caller()[0]
            with original_open(path, "rb") as handle:
                text = handle.read().decode("utf-8", "replace")
            item = event("load", None, (caller[0], None, None), 1)
            item["file"] = relative(path) or path
            item["keys"] = env_file_keys(text)
            write([item])

        guarded(action)

    class TracedEnviron(MutableMapping):
        """``os.environ`` that records access and delegates to the original."""

        def __init__(self, inner):
            self._inner = inner

        def __getattr__(self, name):
            if name == "_inner":
                raise AttributeError(name)
            return getattr(self._inner, name)

        def __getitem__(self, key):
            record("read", key)
            return self._inner[key]

        def __setitem__(self, key, value):
            record("set", key)
            self._inner[key] = value

        def __delitem__(self, key):
            record("delete", key)
            del self._inner[key]

        def __iter__(self):
            record("enumerate")
            return iter(self._inner)

        def __len__(self):
            return len(self._inner)

        def __contains__(self, key):
            record("read", key)
            return key in self._inner

        def __repr__(self):
            return repr(self._inner)

        def __or__(self, other):
            return self._inner | other

        def __ror__(self, other):
            return other | dict(self._inner)

        def __ior__(self, other):
            self.update(other)
            return self

        def get(self, key, default=None):
            record("read", key)
            return self._inner.get(key, default)

        def keys(self):
            record("enumerate")
            return self._inner.keys()

        def items(self):
            record("enumerate")
            return self._inner.items()

        def values(self):
            record("enumerate")
            return self._inner.values()

        def copy(self):
            record("enumerate")
            return self._inner.copy()

        def setdefault(self, key, value=None):
            record("read", key)
            return self._inner.setdefault(key, value)

    def traced_getenv(key, default=None):
        record("read", key)
        return original_environ.get(key, default)

    def traced_open(file, mode="r", *args, **kwargs):
        handle = original_open(file, mode, *args, **kwargs)
        try:
            note_load(file, mode)
        except Exception:
            pass
        return handle

    write([event("start", None, ("python", None, None), 1)])
    os.environ = TracedEnviron(original_environ)
    os.getenv = traced_getenv
    builtins.open = traced_open
    io.open = traced_open
    atexit.register(flush)
    if hasattr(os, "register_at_fork"):
        os.register_at_fork(after_in_child=reset_after_fork)


def _chain_sitecustomize():
    """Runs the ``sitecustomize`` module that this one shadows, if any."""
    import importlib.machinery
    import importlib.util

    def normalized(entry):
        return os.path.normcase(os.path.abspath(entry or os.curdir))

    paths = [entry for entry in sys.path if normalized(entry) != _HOOK_DIR]
    spec = importlib.machinery.PathFinder.find_spec("sitecustomize", paths)
    if spec is None or spec.loader is None:
        return
    if spec.origin and normalized(spec.origin) == _HOOK_FILE:
        return
    module = importlib.util.module_from_spec(spec)
    sys.modules["_envsift_chained_sitecustomize"] = module
    spec.loader.exec_module(module)


try:
    _trace_file = os.environ.get(_TRACE_FILE_ENV)
    if _trace_file:
        _install(_trace_file)
except Exception:
    pass

try:
    _chain_sitecustomize()
except Exception as error:
    sys.stderr.write(
        "Error in sitecustomize; set PYTHONVERBOSE for traceback:\n%s: %s\n"
        % (type(error).__name__, error)
    )
