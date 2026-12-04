#!/usr/bin/env python3
"""Stdio smoke test: initialize, tools/list per tier, and optionally one tool call.

    scripts/mcp_smoke.py [path/to/jenkins-mcp] [--call whoami]

Without real JENKINS_* env it uses a dummy controller, which is enough for the
handshake and tool list (no request is sent before a tool call).
"""
import json, os, subprocess, sys

BIN = next((a for a in sys.argv[1:] if not a.startswith("--") and a != "whoami"), "target/release/jenkins-mcp")
CALL = sys.argv[sys.argv.index("--call") + 1] if "--call" in sys.argv else None
EXPECTED = {
    "read": {"whoami", "job_list", "job_get", "build_get", "build_diagnose", "build_log",
             "log_search", "test_failed", "build_watch"},
}
EXPECTED["write"] = EXPECTED["read"] | {"build_trigger"}
EXPECTED["danger"] = EXPECTED["write"] | {"build_stop"}


def session(tier):
    env = dict(os.environ)
    env.setdefault("JENKINS_URL", "http://localhost:9")
    env.setdefault("JENKINS_USER", "smoke")
    env.setdefault("JENKINS_API_TOKEN", "smoke")
    env["JENKINS_TIER"] = tier
    p = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         env=env, text=True)

    def rpc(id_, method, params=None):
        msg = {"jsonrpc": "2.0", "method": method, "params": params or {}}
        if id_ is not None:
            msg["id"] = id_
        p.stdin.write(json.dumps(msg) + "\n")
        p.stdin.flush()
        if id_ is None:
            return None
        while True:
            line = p.stdout.readline()
            if not line:
                raise SystemExit(f"server closed stdout; stderr:\n{p.stderr.read()}")
            m = json.loads(line)  # any non-JSON on stdout is a bug
            if "method" not in m and m.get("id") == id_:
                return m

    init = rpc(1, "initialize", {
        "protocolVersion": "2025-11-25",
        "capabilities": {"elicitation": {"form": {}}},
        "clientInfo": {"name": "smoke", "version": "0"},
    })["result"]
    rpc(None, "notifications/initialized")
    tools = rpc(2, "tools/list")["result"]["tools"]
    result = rpc(3, "tools/call", {"name": CALL, "arguments": {}})["result"] if CALL else None
    p.stdin.close()
    p.wait(timeout=10)
    return init, tools, result


ok = True
for tier, want in EXPECTED.items():
    init, tools, result = session(tier)
    names = {t["name"] for t in tools}
    good = names == want
    ok &= good
    print(f"{'ok  ' if good else 'FAIL'} tier={tier:<6} protocol={init['protocolVersion']} "
          f"server={init['serverInfo']['name']} tools={len(names)}")
    if not good:
        print(f"     missing={sorted(want - names)} extra={sorted(names - want)}")
    for t in tools:
        if "outputSchema" not in t and t["name"] != "whoami":
            print(f"     note: {t['name']} has no outputSchema")
    if result is not None and tier == "read":
        print(json.dumps(result, indent=2)[:2000])

stop = next(t for t in session("danger")[1] if t["name"] == "build_stop")
print("build_stop annotations:", stop.get("annotations"))
sys.exit(0 if ok else 1)
