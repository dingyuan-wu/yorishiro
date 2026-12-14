"""mflux-server：常驻的本地图像生成服务（MLX）。

可选的模型见 MODELS，同一时间只加载一个：请求里的 model 和已加载的不同就先卸载再换。
模型留在内存里，空闲超时后自动卸载，下次请求再加载。
接口兼容 OpenAI 的 POST /v1/images/generations，只监听 127.0.0.1，不做鉴权。
"""

import os
import argparse
import base64
import dataclasses
import gc
import json
import logging
import signal
import threading
import time
import uuid
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from http import HTTPStatus
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

log = logging.getLogger("mflux-server")

MAX_SIDE = 2048
MAX_N = 4
MAX_REFS = 4
MAX_PROMPT_CHARS = 20_000
MAX_BODY_BYTES = 1024 * 1024
MAX_SEED = 2**64 - MAX_N - 1

# 名字 -> (模型目录名, 能不能用参考图, 默认步数；None 表示用 mflux 给这个模型的默认值, 画完是否立即卸载)
MODELS = {
    "z-image-turbo": ("z-image-turbo-8bit", False, 9, False),
    "flux3-klein": ("flux3-image-klein-8bit", True, None, False),
    # 权重 17 GB + Metal 缓冲常驻会挤压本机 LLM（oMLX）的预检内存上限；画完立即卸载（再加载约 3.8s）
    "qwen-image-edit": ("qwen-image-2.1-turbo-edit-8bit", True, None, True),
}


def load_model(name: str, path: Path):
    """各模型的加载方式不一样。Klein 加载编辑版：同一份权重，没有参考图时按文生图走。"""
    if name == "z-image-turbo":
        from mflux.models.z_image import ZImageTurbo

        return ZImageTurbo(model_path=str(path))
    if name == "flux3-klein":
        from mflux.models.flux3 import Flux3KleinEdit

        return Flux3KleinEdit(model_path=str(path))
    from mflux.models.common.config.model_config import ModelConfig
    from mflux.models.qwen21.variants.edit.qwen_image_21_edit import QwenImage21Edit

    # 显式给 Turbo 的配置：本地目录名推断不出来，会按基础版的 20 步走
    return QwenImage21Edit(model_path=str(path), model_config=ModelConfig.qwen_image_21_turbo())


def attach_memory_saver(model) -> None:
    """单张大图生成时逐步释放编码器和 transformer，压低推理峰值内存（模型随后会被卸载）。"""
    from mflux.callbacks.instances.memory_saver import MemorySaver

    model.callbacks.register(MemorySaver(model=model, keep_transformer=False, cache_limit_bytes=None))


def run_model(name: str, model, p: "GenParams", seed: int):
    refs = list(p.refs) if MODELS[name][1] else []
    kw = dict(seed=seed, prompt=p.prompt, num_inference_steps=p.steps, width=p.width, height=p.height)
    if name == "flux3-klein" and not refs:
        from mflux.models.flux3 import Flux3Klein

        return Flux3Klein.generate_image(model, **kw)
    if refs:
        kw["image_paths"] = refs
    return model.generate_image(**kw)


@dataclass(frozen=True)
class GenParams:
    prompt: str
    width: int
    height: int
    n: int
    seed: int | None
    steps: int | None
    b64: bool
    model: str | None
    refs: tuple[str, ...]


def _is_int(x) -> bool:
    return isinstance(x, int) and not isinstance(x, bool)


def parse_request(body: dict, allowed_ref_dirs: tuple[Path, ...] | None = None) -> GenParams:
    """校验并解析请求体。字段不合法时抛 ValueError（返回 400）。"""
    prompt = body.get("prompt")
    if not isinstance(prompt, str) or not prompt.strip():
        raise ValueError("prompt 不能为空")
    if len(prompt) > MAX_PROMPT_CHARS:
        raise ValueError(f"prompt 过长，最多 {MAX_PROMPT_CHARS} 字符")

    size = body.get("size")
    if size is None:
        size = "1024x1024"
    try:
        w, h = (int(x) for x in str(size).lower().split("x"))
    except ValueError:
        raise ValueError(f"size 格式应为 WxH，收到 {size!r}") from None
    if not (256 <= w <= MAX_SIDE and 256 <= h <= MAX_SIDE) or w % 16 or h % 16:
        raise ValueError(f"size 的宽高需在 256–{MAX_SIDE} 之间且为 16 的倍数，收到 {w}x{h}")

    n = body.get("n")
    if n is None:
        n = 1
    if not _is_int(n) or not 1 <= n <= MAX_N:
        raise ValueError(f"n 需在 1–{MAX_N} 之间")

    seed = body.get("seed")
    if seed is not None and (not _is_int(seed) or not 0 <= seed <= MAX_SEED):
        raise ValueError(f"seed 需为 0–{MAX_SEED} 之间的整数")

    steps = body.get("steps")
    if steps is not None and (not _is_int(steps) or not 1 <= steps <= 50):
        raise ValueError("steps 需在 1–50 之间")

    model = body.get("model")
    if model is not None and model not in MODELS:
        raise ValueError(f"没有这个模型：{model!r}，可选 {', '.join(MODELS)}")
    if model == "qwen-image-edit" and (w % 32 or h % 32):
        raise ValueError(f"qwen-image-edit 的宽高需为 32 的倍数，收到 {w}x{h}")

    refs = body.get("reference_images")
    if refs is None:
        refs = []
    if not isinstance(refs, list) or len(refs) > MAX_REFS:
        raise ValueError(f"reference_images 需为最多 {MAX_REFS} 个存在的本机图片路径")
    resolved_refs: list[str] = []
    roots = tuple(d.resolve() for d in allowed_ref_dirs) if allowed_ref_dirs else None
    for r in refs:
        if not isinstance(r, str):
            raise ValueError(f"reference_images 需为最多 {MAX_REFS} 个存在的本机图片路径")
        p = Path(r).resolve()
        if not p.is_file():
            raise ValueError(f"reference_images 需为最多 {MAX_REFS} 个存在的本机图片路径")
        if roots is not None and not any(p.is_relative_to(root) for root in roots):
            raise ValueError("reference_images 路径不在允许目录内")
        resolved_refs.append(str(p))

    fmt = body.get("response_format")
    if fmt is None:
        fmt = "b64_json"
    if fmt not in ("b64_json", "path"):
        raise ValueError("response_format 只支持 b64_json 或 path")

    return GenParams(prompt.strip(), w, h, n, seed, steps, fmt == "b64_json", model, tuple(resolved_refs))


class Engine:
    """持有模型；空闲超时卸载。

    MLX 的 stream 绑定线程，模型在哪个线程加载就只能在哪个线程用，
    所以加载、生成、卸载全部交给同一个工作线程执行，顺带实现了串行生成。
    """

    def __init__(self, models_dir: Path, default_model: str, output_dir: Path, idle_unload: int):
        self.models_dir = models_dir
        self.default_model = default_model
        self.output_dir = output_dir
        self.idle_unload = idle_unload
        self._model = None
        self._name = None  # 已加载的是哪个
        self._slots = threading.BoundedSemaphore(3)
        self._worker = ThreadPoolExecutor(max_workers=1, thread_name_prefix="mlx")
        self._last_used = time.monotonic()
        if idle_unload > 0:
            threading.Thread(target=self._idle_watch, daemon=True).start()

    @property
    def loaded(self) -> str | None:
        return self._name

    def available(self) -> list[str]:
        """模型目录在的那些"""
        return [n for n, (d, *_) in MODELS.items() if (self.models_dir / d).is_dir()]

    def _load(self, name: str):
        if self._name != name:
            # 先确认目标模型目录存在再卸载旧模型，避免切到一个未下载模型把当前模型白白卸掉
            path = self.models_dir / MODELS[name][0]
            if not path.is_dir():
                raise ValueError(f"模型 {name} 的目录不存在：{path}")
            self._unload()  # 一次只放一个模型，先腾内存
            t = time.monotonic()
            try:
                self._model, self._name = load_model(name, path), name
            except Exception:
                self._clear_cache()
                raise
            self._last_used = time.monotonic()
            log.info("模型已加载：%s（%.1fs）", path, time.monotonic() - t)
        return self._model

    def _clear_cache(self):
        import mlx.core as mx

        gc.collect()
        mx.clear_cache()

    def _unload(self):
        if self._model is None:
            return
        log.info("卸载模型 %s", self._name)
        self._model = self._name = None
        self._clear_cache()

    def _unload_if_idle(self):
        if self._model is not None and time.monotonic() - self._last_used > self.idle_unload:
            log.info("空闲超过 %ds", self.idle_unload)
            self._unload()

    def _idle_watch(self):
        while True:
            time.sleep(min(30, self.idle_unload))
            try:
                self._worker.submit(self._unload_if_idle).result()
            except Exception:
                log.exception("空闲卸载巡检失败")

    def preload(self):
        self._worker.submit(self._load, self.default_model).result()
        self._last_used = time.monotonic()

    def generate(self, p: GenParams) -> list[dict]:
        if not self._slots.acquire(blocking=False):
            raise QueueFull()
        try:
            return self._worker.submit(self._generate, p).result()
        finally:
            self._slots.release()

    def _generate(self, p: GenParams) -> list[dict]:
        import random

        name = p.model or self.default_model
        unload_after = MODELS[name][3]
        model = None
        img = None
        used_model = False
        try:
            model = self._load(name)
            used_model = True
            if unload_after and p.n == 1:
                attach_memory_saver(model)
            if p.refs and not MODELS[name][1]:
                log.warning("%s 不支持参考图，忽略 %d 张", name, len(p.refs))
            if p.steps is None and MODELS[name][2]:
                p = dataclasses.replace(p, steps=MODELS[name][2])
            self.output_dir.mkdir(parents=True, exist_ok=True)
            base_seed = p.seed if p.seed is not None else random.randrange(2**31)
            out = []
            for i in range(p.n):
                seed = base_seed + i
                t = time.monotonic()
                img = run_model(name, model, p, seed)
                # 加随机后缀防同秒同 seed 文件名碰撞导致 mflux 另存为 _1.png 与返回路径错位
                path = self.output_dir / f"{time.strftime('%Y%m%d-%H%M%S')}-{seed}-{uuid.uuid4().hex[:8]}.png"
                img.save(path=path)
                log.info("出图 %s %dx%d 参考图%d seed=%d %.1fs -> %s", name, p.width, p.height, len(p.refs), seed, time.monotonic() - t, path)
                item = {"path": str(path), "seed": seed, "revised_prompt": p.prompt, "model": name}
                if p.b64:
                    item["b64_json"] = base64.b64encode(path.read_bytes()).decode()
                if getattr(img, "image", None) is not None:
                    try:
                        img.image.close()
                    except Exception:
                        pass
                img = None
                out.append(item)
                if i + 1 < p.n:
                    self._clear_cache()
            return out
        finally:
            img = None
            if model is not None and not unload_after:
                cache = getattr(model, "prompt_cache", None)
                if isinstance(cache, dict):
                    cache.clear()
            model = None
            self._last_used = time.monotonic()
            if used_model:
                if unload_after:
                    self._unload()
                else:
                    self._clear_cache()


class QueueFull(Exception):
    pass


class BoundedServer(ThreadingHTTPServer):
    def __init__(self, *args):
        self.slots = threading.BoundedSemaphore(12)
        super().__init__(*args)

    def process_request(self, request, client_address):
        if not self.slots.acquire(blocking=False):
            try:
                request.sendall(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            finally:
                self.shutdown_request(request)
            return
        try:
            super().process_request(request, client_address)
        except Exception:
            self.slots.release()
            raise

    def process_request_thread(self, request, client_address):
        try:
            super().process_request_thread(request, client_address)
        finally:
            self.slots.release()


def make_handler(engine: Engine, port: int, allowed_ref_dirs: tuple[Path, ...]):
    allowed_hosts = {f"127.0.0.1:{port}", f"localhost:{port}", "127.0.0.1", "localhost"}

    class Handler(BaseHTTPRequestHandler):
        timeout = 30

        def _send(self, status: int, payload: dict):
            data = json.dumps(payload, ensure_ascii=False).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json; charset=utf-8")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def _error(self, status: int, msg: str):
            self._send(status, {"error": {"message": msg, "type": "invalid_request_error" if 400 <= status < 500 else "server_error"}})

        def _origin_ok(self) -> bool:
            host = (self.headers.get("Host") or "").strip().lower()
            if host and host not in allowed_hosts:
                return False
            origin = (self.headers.get("Origin") or "").strip().lower()
            if origin and origin not in {f"http://127.0.0.1:{port}", f"http://localhost:{port}"}:
                return False
            return True

        def do_GET(self):
            if not self._origin_ok():
                return self._error(403, "拒绝非本机来源")
            if self.path == "/health":
                self._send(200, {"status": "ok", "model": engine.loaded, "model_loaded": engine.loaded is not None})
            elif self.path == "/v1/models":
                self._send(200, {"object": "list", "data": [{"id": n, "object": "model", "owned_by": "local", "reference_images": MODELS[n][1]} for n in engine.available()]})
            else:
                self._error(404, f"未知路径 {self.path}")

        def do_POST(self):
            if not self._origin_ok():
                return self._error(403, "拒绝非本机来源")
            if self.path != "/v1/images/generations":
                return self._error(404, f"未知路径 {self.path}")
            ctype = (self.headers.get("Content-Type") or "").split(";")[0].strip().lower()
            if ctype != "application/json":
                return self._error(415, "Content-Type 需为 application/json")
            try:
                length = int(self.headers.get("Content-Length", 0))
            except ValueError:
                return self._error(400, "Content-Length 不合法")
            if length < 0:
                return self._error(400, "Content-Length 不能为负")
            if length > MAX_BODY_BYTES:
                return self._error(413, f"请求体超过上限 {MAX_BODY_BYTES} 字节")
            try:
                body = json.loads(self.rfile.read(length) or b"{}")
                if not isinstance(body, dict):
                    raise ValueError("请求体需为 JSON 对象")
                params = parse_request(body, allowed_ref_dirs=allowed_ref_dirs)
            except (ValueError, json.JSONDecodeError) as e:
                return self._error(400, str(e))
            try:
                data = engine.generate(params)
            except QueueFull:
                return self._error(429, "生成队列已满，请稍后重试")
            except ValueError as e:  # 选的模型没下载
                return self._error(400, str(e))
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
    ap.add_argument("--models-dir", type=Path, default=Path("~/models/mflux"), help="各模型目录所在的地方")
    ap.add_argument("--model", choices=list(MODELS), default="z-image-turbo", help="请求里没指定 model 时用的模型")
    # 和应用的数据目录放在一起；YORISHIRO_HOME 改了数据目录时跟着走
    home = Path(os.environ.get("YORISHIRO_HOME", "~/.yorishiro")).expanduser()
    ap.add_argument("--output-dir", type=Path, default=home / "images")
    ap.add_argument("--idle-unload", type=int, default=600, help="空闲多少秒后卸载模型，0 表示不卸载")
    ap.add_argument("--preload", action="store_true", help="启动时立即加载模型，而不是等第一次请求")
    args = ap.parse_args()

    logging.basicConfig(level=logging.INFO, format="%(asctime)s %(levelname)s %(message)s")
    out_dir = args.output_dir.expanduser()
    engine = Engine(args.models_dir.expanduser(), args.model, out_dir, args.idle_unload)
    if not engine.available():
        raise SystemExit(f"{args.models_dir} 下一个模型都没有，需要 {', '.join(d for d, *_ in MODELS.values())} 之一")
    if args.preload:
        engine.preload()

    allowed_ref_dirs = (out_dir, home / "roles")
    server = BoundedServer(("127.0.0.1", args.port), make_handler(engine, args.port, allowed_ref_dirs))
    server.daemon_threads = True
    signal.signal(signal.SIGTERM, lambda *_: threading.Thread(target=server.shutdown, daemon=True).start())
    log.info("监听 http://127.0.0.1:%d（可用模型 %s）", args.port, ", ".join(engine.available()))
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass
    finally:
        server.server_close()
        engine._worker.shutdown(wait=False, cancel_futures=True)


if __name__ == "__main__":
    main()
