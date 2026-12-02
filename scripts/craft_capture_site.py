#!/usr/bin/env python3
"""Drive craft-anything's MCP server over stdio to capture a website.

Mirrors what Rednow does for agent runs: one MCP session keeps the browser
page open across tool calls (web_site_open -> web_site_capture), which the
stateless CLI cannot do per its own remediation message.

Usage: python3 scripts/craft_capture_site.py <url> [output.json]
"""
import json
import queue
import subprocess
import sys
import threading
import time

def main():
    if len(sys.argv) < 2:
        print(__doc__)
        sys.exit(1)
    url = sys.argv[1]
    out_path = sys.argv[2] if len(sys.argv) > 2 else None

    import pathlib, time
    project_dir = str(pathlib.Path(".rednow/craft-project").resolve())
    manifest = pathlib.Path(project_dir) / "craft.json"
    if not manifest.exists():
        pathlib.Path(project_dir).mkdir(parents=True, exist_ok=True)
        now = int(time.time() * 1000)
        manifest.write_text(json.dumps({
            "name": "wonder-study",
            "request": "Study Wonder (wonder.design) for Rednow",
            "target": {"kind": "website", "url": url},
            "created_ms": now,
            "updated_ms": now,
            "status": "new",
        }, indent=2))

    proc = subprocess.Popen(
        ["craft-anything-cli", "mcp", "--all-tools", "--project", project_dir, "--allow-run"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        text=True,
        bufsize=1,
    )

    q: "queue.Queue[dict]" = queue.Queue()

    def reader():
        for line in proc.stdout:
            line = line.strip()
            if not line:
                continue
            try:
                q.put(json.loads(line))
            except json.JSONDecodeError:
                continue
        q.put({"__eof__": True})

    threading.Thread(target=reader, daemon=True).start()

    next_id = [0]

    def send(method, params=None, notify=False):
        msg = {"jsonrpc": "2.0", "method": method}
        if params is not None:
            msg["params"] = params
        if not notify:
            next_id[0] += 1
            msg["id"] = next_id[0]
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()
        return msg.get("id")

    def wait_response(req_id, timeout):
        """Wait for the JSON-RPC response matching req_id, skipping notifications."""
        deadline = time.time() + timeout
        while time.time() < deadline:
            try:
                msg = q.get(timeout=max(0.1, deadline - time.time()))
            except queue.Empty:
                break
            if msg.get("__eof__"):
                break
            if msg.get("id") == req_id and ("result" in msg or "error" in msg):
                return msg
            # progress/log notifications: show but keep waiting
            if msg.get("method"):
                print(f"  [notif] {msg['method']}", file=sys.stderr)
        return {"error": {"message": f"timeout waiting for id {req_id}"}}

    results = {}

    rid = send("initialize", {
        "protocolVersion": "2025-06-18",
        "capabilities": {},
        "clientInfo": {"name": "rednow-capture", "version": "0.1.0"},
    })
    results["initialize"] = wait_response(rid, 30)

    send("notifications/initialized", notify=True)

    # Pre-allow web actions for this project (kind-based approvals, like Rednow's)
    appr_args = {"project": project_dir, "kind": "web", "mode": "allow"}
    rid = send("tools/call", {"name": "project_approvals_set", "arguments": appr_args})
    resp = wait_response(rid, 30)
    ok = resp and not resp.get("result", {}).get("isError")
    print(f"approvals_set {appr_args} -> {'ok' if ok else 'rejected: ' + json.dumps(resp)[:300]}", file=sys.stderr)

    t0 = time.time()
    rid = send("tools/call", {"name": "web_site_open", "arguments": {"url": url}})
    results["web_site_open"] = wait_response(rid, 200)
    print(f"web_site_open took {time.time()-t0:.1f}s", file=sys.stderr)

    t1 = time.time()
    import pathlib
    # Keep captures out of the repository; they are local research artifacts.
    out_dir = str(pathlib.Path(f".rednow/captures/capture-{int(time.time())}").resolve())
    rid = send("tools/call", {"name": "web_site_capture", "arguments": {"output_directory": out_dir}})
    results["web_site_capture"] = wait_response(rid, 200)
    print(f"web_site_capture took {time.time()-t1:.1f}s", file=sys.stderr)

    try:
        proc.terminate()
    except OSError:
        pass

    def summarize(m):
        if not isinstance(m, dict):
            return m
        text = json.dumps(m)
        return text if len(text) < 800 else text[:800] + "...(truncated)"

    print("open:    ", summarize(results["web_site_open"]), file=sys.stderr)
    print("capture: ", summarize(results["web_site_capture"]), file=sys.stderr)

    if out_path:
        with open(out_path, "w") as f:
            json.dump(results, f, indent=2)
        print(f"saved -> {out_path}")

if __name__ == "__main__":
    main()
