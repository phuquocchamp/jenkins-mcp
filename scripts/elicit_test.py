#!/usr/bin/env python3
"""build_stop confirmation round trip against a stub Jenkins.

    scripts/elicit_test.py [path/to/jenkins-mcp]

Checks that a declined dialog sends no POST, an accepted one sends exactly one,
and a client without elicitation gets NEEDS_CONFIRMATION unless confirm=true.
"""
import http.server, json, os, subprocess, sys, threading

BIN = sys.argv[1] if len(sys.argv) > 1 else "target/release/jenkins-mcp"
posts = []


class Stub(http.server.BaseHTTPRequestHandler):
    def do_POST(self):
        posts.append(self.path)
        self.send_response(302)
        self.send_header("Location", "/job/app/7/")
        self.end_headers()

    def do_GET(self):
        self.send_response(404)
        self.end_headers()

    def log_message(self, *a):
        pass


srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Stub)
threading.Thread(target=srv.serve_forever, daemon=True).start()


def stop_build(capabilities, answer=None, confirm=False):
    """Calls build_stop; `answer` is the client's reply to elicitation/create."""
    env = dict(os.environ, JENKINS_URL=f"http://127.0.0.1:{srv.server_port}", JENKINS_USER="u",
               JENKINS_API_TOKEN="t", JENKINS_TIER="danger", JENKINS_ALLOWED_JOBS="")
    p = subprocess.Popen([BIN], stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                         env=env, text=True)
    send = lambda m: (p.stdin.write(json.dumps(m) + "\n"), p.stdin.flush())
    asked = []

    def call(id_, method, params):
        send({"jsonrpc": "2.0", "id": id_, "method": method, "params": params})
        while True:
            m = json.loads(p.stdout.readline())
            if "method" in m:  # a server request or notification, never our response
                if m["method"] == "elicitation/create":
                    asked.append(m["params"]["message"])
                    send({"jsonrpc": "2.0", "id": m["id"], "result": answer})
                continue
            if m.get("id") == id_:
                return m["result"]

    call(1, "initialize", {"protocolVersion": "2025-11-25", "capabilities": capabilities,
                           "clientInfo": {"name": "t", "version": "0"}})
    send({"jsonrpc": "2.0", "method": "notifications/initialized"})
    r = call(2, "tools/call", {"name": "build_stop", "arguments": {"job": "app", "ref": 7, "confirm": confirm}})
    p.stdin.close()
    p.wait(timeout=10)
    text = r["content"][0]["text"]
    return r.get("isError", False), json.loads(text), asked


def check(name, cond):
    print(("ok   " if cond else "FAIL ") + name)
    return cond


ok = True
elicit = {"elicitation": {}}  # bare capability, as older clients send it

posts.clear()
err, body, asked = stop_build(elicit, {"action": "decline"}, confirm=True)
ok &= check("declined dialog: POLICY_DENIED, no POST, even with confirm=true",
            err and body["code"] == "POLICY_DENIED" and not posts and len(asked) == 1)

posts.clear()
err, body, asked = stop_build(elicit, {"action": "accept", "content": {"confirm": False}})
ok &= check("accepted with confirm=false: refused, no POST", err and not posts)

posts.clear()
err, body, asked = stop_build(elicit, {"action": "accept", "content": {"confirm": True}})
ok &= check("accepted: stopped, one POST /job/app/7/stop",
            not err and body.get("stopped") and posts == ["/job/app/7/stop"])
print("     prompt:", asked[0].replace("\n", " | ") if asked else None)

posts.clear()
err, body, asked = stop_build({})
ok &= check("no elicitation, confirm=false: NEEDS_CONFIRMATION, no POST",
            err and body["code"] == "NEEDS_CONFIRMATION" and not posts and not asked)

posts.clear()
err, body, asked = stop_build({}, confirm=True)
ok &= check("no elicitation, confirm=true: stopped", not err and posts == ["/job/app/7/stop"])

srv.shutdown()
sys.exit(0 if ok else 1)
