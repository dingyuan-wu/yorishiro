"""macOS native Tauri regression. Only the model and image endpoints are simulated."""
import base64
import json
import os
from pathlib import Path
import queue
import sqlite3
import shutil
import subprocess
import tempfile
import threading
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer

ROOT = Path(__file__).resolve().parents[1]
DIST = ROOT / "dist"
results = queue.Queue()
phase = "first"
images = []
pixel = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQIHWP4z8DwHwAFAAH/VscvDQAAAABJRU5ErkJggg=="


class Server(SimpleHTTPRequestHandler):
    def __init__(self, *args):
        super().__init__(*args, directory=str(DIST))

    def log_message(self, *_):
        pass

    def reply(self, body, kind="text/plain"):
        self.send_response(200)
        self.send_header("Content-Type", kind + "; charset=utf-8")
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(body.encode())

    def do_GET(self):
        if self.path == "/":
            html = (DIST / "index.html").read_text()
            html = "\n".join(line for line in html.splitlines() if "fonts.google" not in line)
            return self.reply(html.replace("</body>", '<script src="/desktop.js" defer></script></body>'), "text/html")
        if self.path == "/desktop.js":
            return self.reply(Path(__file__).with_suffix(".js").read_text(), "application/javascript")
        if self.path == "/health":
            return self.reply('{"status":"ok"}')
        if self.path == "/phase":
            return self.reply(phase)
        if self.path == "/started":
            return self.reply(images[-1] if images else "")
        return super().do_GET()

    def do_POST(self):
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        if self.path == "/result":
            self.reply("ok")
            results.put(raw.decode())
            return
        request = json.loads(raw)
        if self.path == "/v1/images/generations":
            action = request["prompt"].split()[0]
            selected = [Path(p).parent.name for p in request.get("reference_images", [])]
            expected = ["identity", "private" if action == "done" else "daily"]
            if selected != expected:
                results.put(f"reference mismatch {selected} vs {expected}")
            images.append(action)
            if action != "done":
                stop.wait(60)
                return
            path = home / "images" / "pixel.png"
            path.parent.mkdir(exist_ok=True)
            path.write_bytes(base64.b64decode(pixel))
            return self.reply(json.dumps({"data": [dict(path=str(path), seed=1, b64_json=pixel)]}))
        if self.path != "/v1/chat/completions":
            return self.send_error(404)
        messages = request["messages"]
        last = messages[-1]["content"]
        delta = {"content": "早安回复 $x^2$" if not images else "收到"}
        if "/prompt 测试草稿" in last:
            if request.get("tools") or "Image prompt drafts" not in messages[0]["content"]:
                results.put("draft exposed tools or reached planner")
            delta = {"content": "春天\n```image-prompt\nSpring garden\n```\n冬天\n```image-prompt\nSnowy garden\n```"}
        elif "long-term memory" in messages[0]["content"] and "## New stretch of the chat" in last:
            stop.wait(1.5)
            delta = {"content": json.dumps({"summary": "聊过近况"})}
        elif "Decide the next step now" in last:
            task = None
            if "Nothing has been done yet" in last:
                task = last.rsplit("画图 ", 1)[-1].split()[0]
            delta = {"content": json.dumps(dict(task=task, private=True))}
        elif request.get("tools") and messages[-1]["role"] == "user":
            action = last.split("Task:")[-1].strip().split()[0]
            args = dict(with_me=True, prompt=action + " a small cat under a tree" * 12, prompt_zh="树下的小猫")
            fn = dict(name="generate_image", arguments=json.dumps(args))
            delta = dict(tool_calls=[dict(index=0, id="draw", type="function", function=fn)])
        event = json.dumps({"choices": [{"delta": delta}]}, ensure_ascii=False)
        self.reply(f"data: {event}\n\ndata: [DONE]\n\n", "text/event-stream")


with tempfile.TemporaryDirectory(prefix="yori-desktop-") as tmp, ThreadingHTTPServer(("127.0.0.1", 0), Server) as server:
    home = Path(tmp)
    url = f"http://127.0.0.1:{server.server_port}"
    for name in ("Alpha", "Beta"):
        role = home / "roles" / name.lower()
        role.mkdir(parents=True)
        for group in ["identity", "daily", "private"]:
            folder = role / "refs" / group
            folder.mkdir(parents=True)
            (folder / "1.png").write_bytes(base64.b64decode(pixel))
        (role / "role.json").write_text(json.dumps(dict(name=name)))
        (role / "prompt.md").write_text("Test role " + name)
    cfg = dict(models=[dict(name="fixture", model="fixture", base_url=url + "/v1")],
               image=dict(url=url, autostart=False,local_model="flux3-klein"), judge=False, suggest=False, greet=False,
               agent=dict(calendar=False, search_url=""))
    (home / "config.yaml").write_text(json.dumps(cfg))
    env = dict(os.environ, YORISHIRO_HOME=tmp, TAURI_CONFIG=json.dumps({
        "identifier": "dev.yorishiro.desktop-test", "build": {"devUrl": url},
    }))
    env["CARGO_TARGET_DIR"] = str(ROOT / "target" / "desktop-test")
    subprocess.run(["cargo", "build", "-p", "yorishiro", "--locked", "--offline"], cwd=ROOT, env=env, check=True)
    binary = home / "yorishiro-test"
    shutil.copy2(ROOT / "target/desktop-test/debug/yorishiro", binary)
    stop = threading.Event()
    threading.Thread(target=server.serve_forever, daemon=True).start()
    for phase, expected in [("first", "kill"), ("restart", "passed")]:
        app = subprocess.Popen([binary], cwd=ROOT, env=env)
        try:
            result = results.get(timeout=50)
            if result != expected:
                raise RuntimeError(result)
        finally:
            if phase == "first":
                app.kill()
            else:
                app.terminate()
            app.wait(timeout=10)
        with sqlite3.connect(home / "yorishiro.db") as db:
            rows = db.execute("SELECT status, image FROM tool_call WHERE name='generate_image' ORDER BY id").fetchall()
            if len(rows) != 3 or rows[0][0] != "ok" or not rows[0][1] or not Path(rows[0][1]).is_file() or rows[1][0] != "cancelled":
                raise RuntimeError(f"Image persistence failed {rows}")
            if phase == "restart" and rows[2][0] != "error":
                raise RuntimeError(f"Interrupted job not marked {rows}")
    stop.set()
    server.shutdown()
    if images != ["done", "cancel", "restart"]:
        raise RuntimeError(f"Unexpected image service calls {images}")
    print("PASS native chat, maintenance progress, roles, draft isolation, image approval, cancellation and crash recovery")
