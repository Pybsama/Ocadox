"""Start the built desktop app in demo mode and check it really works.

    python scripts/app-smoke.py path/to/ocadox-app

It makes a small git project, opens the app on it, waits for the app's
local port (.ocadox/serve.json, used by the VS Code extension and `ocadox mcp`),
then through that port asks a question and runs a task with the demo models,
and checks both finish. The app is closed at the end. Used by CI on every
push and before every release; works on Windows, macOS and Linux.
"""
import json
import os
import subprocess
import sys
import tempfile
import time
import urllib.request


def fail(msg, app=None, log=None):
    print("FAILED: " + msg)
    if log and os.path.exists(log):
        print("--- app output ---")
        print(open(log, encoding="utf-8", errors="replace").read()[-4000:])
    if app:
        app.kill()
    sys.exit(1)


def main():
    exe = os.path.abspath(sys.argv[1])
    ws = tempfile.mkdtemp(prefix="ocadox-smoke-")
    git = lambda *a: subprocess.run(["git", *a], cwd=ws, check=True, capture_output=True)
    git("init", "-q")
    with open(os.path.join(ws, "README.md"), "w") as f:
        f.write("# smoke\n")
    git("add", ".")
    git("-c", "user.name=ci", "-c", "user.email=ci@example.com", "commit", "-qm", "init")

    log = os.path.join(ws, "app.log")
    out = open(log, "w")
    app = subprocess.Popen([exe, "--demo", "--workspace=" + ws], stdout=out, stderr=subprocess.STDOUT)
    info_path = os.path.join(ws, ".ocadox", "serve.json")
    info = None
    for _ in range(120):
        if app.poll() is not None:
            fail("the app exited right away (code %s)" % app.returncode, None, log)
        if os.path.exists(info_path):
            try:
                info = json.load(open(info_path))
                break
            except ValueError:
                pass
        time.sleep(1)
    if not info:
        fail("the app never opened its local port (.ocadox/serve.json)", app, log)
    print("App is up on " + info["url"])

    def call(method, *args):
        req = urllib.request.Request(info["url"] + "/api/" + method, data=json.dumps(list(args)).encode(), headers={"content-type": "application/json", "x-ocadox-token": info["token"]})
        with urllib.request.urlopen(req, timeout=30) as r:
            j = json.load(r)
        if not j.get("ok"):
            fail("%s: %s" % (method, j.get("error")), app, log)
        return j["result"]

    st = call("state")
    print("Workspace: %s, %d models" % (st.get("workspace"), len(st.get("models", []))))

    def finish(run_id, what):
        for _ in range(180):
            r = call("runInfo", run_id)
            if not r["active"]:
                if r["state"] != "done":
                    fail("%s ended %s: %s" % (what, r["state"], r.get("error")), app, log)
                return r
            time.sleep(1)
        fail(what + " didn't finish in 3 minutes", app, log)

    q = call("startRun", "What does this project do?", {"mode": "ask", "quiet": True})
    r = finish(q["runId"], "the question")
    if not r.get("answer"):
        fail("the question came back with no answer", app, log)
    print("Question answered.")

    t = call("startRun", "add a greeting module", {"quiet": True})
    r = finish(t["runId"], "the task")
    if not r.get("files"):
        fail("the task finished without changing anything", app, log)
    print("Task done: %d files changed." % r["files"])

    app.kill()
    print("The desktop app works.")


if __name__ == "__main__":
    main()
