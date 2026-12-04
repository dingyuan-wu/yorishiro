"""mflux-server：常驻的本地图像生成服务（Z-Image Turbo，MLX）。

模型只加载一次留在内存里，空闲超时后自动卸载，下次请求再加载。
接口兼容 OpenAI 的 POST /v1/images/generations，只监听 127.0.0.1，不做鉴权。
"""

import os
import argparse
import base64
import gc
import io
import json
import logging
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

log = logging.getLogger("mflux-server")

MODEL_NAME = "z-image-turbo"
MAX_SIDE = 2048
MAX_N = 4


@dataclass(frozen=True)
class GenParams:
    prompt: str
    width: int
    height: int
    n: int
    seed: int | None
    steps: int
    b64: bool


def parse_request(body: dict, default_steps: int) -> GenParams:
    """校验并解析请求体。字段不合法时抛 ValueError（返回 400）。"""
    prompt = body.get("prompt")
    if not isinstance(prompt, str) or not prompt.strip():
        raise ValueError("prompt 不能为空")

    size = body.get("size", "1024x1024")
    try:
        w, h = (int(x) for x in str(size).lower().split("x"))
    except ValueError:
        raise ValueError(f"size 格式应为 WxH，收到 {size!r}") from None
    if not (256 <= w <= MAX_SIDE and 256 <= h <= MAX_SIDE) or w % 16 or h % 16:
        raise ValueError(f"size 的宽高需在 256–{MAX_SIDE} 之间且为 16 的倍数，收到 {w}x{h}")

    n = body.get("n", 1)
    if not isinstance(n, int) or not 1 <= n <= MAX_N:
        raise ValueError(f"n 需在 1–{MAX_N} 之间")

    seed = body.get("seed")
    if seed is not None and (not isinstance(seed, int) or seed < 0):
        raise ValueError("seed 需为非负整数")

    steps = body.get("steps", default_steps)
    if not isinstance(steps, int) or not 1 <= steps <= 50:
        raise ValueError("steps 需在 1–50 之间")

    fmt = body.get("response_format", "b64_json")
    if fmt not in ("b64_json", "path"):
        raise ValueError("response_format 只支持 b64_json 或 path")

    return GenParams(prompt.strip(), w, h, n, seed, steps, fmt == "b64_json")


class Engine:
    """持有模型；空闲超时卸载。

    MLX 的 stream 绑定线程，模型在哪个线程加载就只能在哪个线程用，
    所以加载、生成、卸载全部交给同一个工作线程执行，顺带实现了串行生成。
    """

    def __init__(self, model_path: Path, output_dir: Path, idle_unload: int, default_steps: int):
        self.model_path = model_path
        self.output_dir = output_dir
        self.idle_unload = idle_unload
        self.default_steps = default_steps
        self._model = None
        self._worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="mlx")
        self._last_used = time.monotonic()
        if idle_unload > 0:
            threading.Thread(target=self._idle_watch, daemon=True).start()

    @property
    def loaded(self) -> bool:
        return self._model is not None

    def _load(self):
        if self._model is None:
            from mflux.models.z_image import ZImageTurbo

            t = time.monotonic()
            self._model = ZImageTurbo(model_path=str(self.model_path))
            log.info("模型已加载：%s（%.1fs）", self.model_path, time.monotonic() - t)
        return self._model

    def _unload(self):
        import mlx.core as mx

        self._model = None
        gc.collect()
        mx.clear_cache()
        log.info("空闲超过 %ds，模型已卸载", self.idle_unload)

    def _unload_if_idle(self):
        if self._model is not None and time.monotonic() - self._last_used > self.idle_unload:
            self._unload()

    def _idle_watch(self):
        while True:
            time.sleep(min(30, self.idle_unload))
            self._worker.submit(self._unload_if_idle).result()

    def preload(self):
        self._worker.submit(self._load).result()
        self._last_used = time.monotonic()

    def generate(self, p: GenParams) -> list[dict]:
        return self._worker.submit(self._generate, p).result()

    def _generate(self, p: GenParams) -> list[dict]:
        import random

        model = self._load()
        self.output_dir.mkdir(parents=True, exist_ok=True)
        base_seed = p.seed if p.seed is not None else random.randrange(2**31)
        out = []
        for i in range(p.n):
            seed = base_seed + i
            t = time.monotonic()
            img = model.generate_image(
                seed=seed, prompt=p.prompt, num_inference_steps=p.steps, width=p.width, height=p.height
            )
            path = self.output_dir / f"{time.strftime('%Y%m%d-%H%M%S')}-{seed}.png"
            img.save(path=path)
            log.info("出图 %dx%d seed=%d %.1fs -> %s", p.width, p.height, seed, time.monotonic() - t, path)
            item = {"path": str(path), "seed": seed, "revised_prompt": p.prompt}
            if p.b64:
                buf = io.BytesIO()
                img.image.save(buf, format="PNG")
                item["b64_json"] = base64.b64encode(buf.getvalue()).decode()
            out.append(item)
        self._last_used = time.monotonic()
        return out


def make_handler(engine: Engine):
    class Handler(BaseHTTPRequestHandler):
        def _send(self, status: int, payload: dict):
            data = json.dumps(payload, ensure_ascii=False).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _error(self, status: int, msg: str):
            self._send(status, {"error": {"message": msg, "type": "invalid_request_error" if status == 400 else "server_error"}})

        def do_GET(self):
            if self.path == "/health":
                self._send(200, {"status": "ok", "model": MODEL_NAME, "model_loaded": engine.loaded})
            elif self.path == "/v1/models":
                self._send(200, {"object": "list", "data": [{"id": MODEL_NAME, "object": "model", "owned_by": "local"}]})
            else:
                self._error(404, f"未知路径 {self.path}")

        def do_POST(self):
            if self.path != "/v1/images/generations":
                return self._error(404, f"未知路径 {self.path}")
            try:
                length = int(self.headers.get("Content-Length", 0))
                body = json.loads(self.rfile.read(length) or b"{}")
                if not isinstance(body, dict):
                    raise ValueError("请求体需为 JSON 对象")
                params = parse_request(body, engine.default_steps)
            except (ValueError, json.JSONDecodeError) as e:
                return self._error(400, str(e))
            try:
                data = engine.generate(params)
            except Exception as e:  # 生成失败不应拖垮服务
                log.exception("生成失败")
                return self._error(500, f"生成失败：{e}")
            self._send(200, {"created": int(time.time()), "data": data})

        def log_message(self, fmt, *args):
            log.debug("%s %s", self.address_string(), fmt % args)

    return Handler


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--port", type=int, default=8188)
    ap.add_argument("--model-path", type=Path, default=Path("~/models/mflux/z-image-turbo-8bit").expanduser())
    # 和应用的数据目录放在一起；YORISHIRO_HOME 改了数据目录时跟着走
    home = Path(os.environ.get("YORISHIRO_HOME", "~/.yorishiro")).expanduser()
    ap.add_argument("--output-dir", type=Path, default=home / "images")
    ap.add_argument("--idle-unload", type=int, default=600, help="空闲多少秒后卸载模型，0 表示不卸载")
    ap.add_argument("--steps", type=int, default=9, help="默认推理步数")
    ap.add_argument("--preload", action="store_true", help="启动时立即加载模型，而不是等第一次请求")
    args = ap.parse_args()

    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    if not args.model_path.is_dir():
        raise SystemExit(f"模型目录不存在：{args.model_path}")

    engine = Engine(args.model_path.expanduser(), args.output_dir.expanduser(), args.idle_unload, args.steps)
    if args.preload:
        engine.preload()

    server = ThreadingHTTPServer(("127.0.0.1", args.port), make_handler(engine))
    log.info("监听 http://127.0.0.1:%d（模型目录 %s）", args.port, args.model_path)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
