"""请求解析与内存释放逻辑的自检，不需要模型：uv run python test_server.py"""

import tempfile
from pathlib import Path
from unittest.mock import patch

import server
from server import Engine, parse_request

p = parse_request({"prompt": " 猫 ", "size": "832x1216", "n": 2, "seed": 7})
assert (p.prompt, p.width, p.height, p.n, p.seed, p.steps, p.b64, p.model, p.refs) == ("猫", 832, 1216, 2, 7, None, True, None, ())

p = parse_request({"prompt": "x", "response_format": "path", "steps": 4, "model": "flux3-klein", "reference_images": [__file__]})
assert (p.width, p.height, p.n, p.seed, p.steps, p.b64, p.model, p.refs) == (1024, 1024, 1, None, 4, False, "flux3-klein", (str(Path(__file__).resolve()),))

# 显式目录白名单：允许的通过，外部拒绝
parse_request({"prompt": "x", "reference_images": [__file__]}, allowed_ref_dirs=(Path(__file__).resolve().parent,))
try:
    parse_request({"prompt": "x", "reference_images": [__file__]}, allowed_ref_dirs=(Path("/tmp"),))
    raise AssertionError("应当拒绝目录外参考图")
except ValueError:
    pass

for bad in [
    {},
    {"prompt": "  "},
    {"prompt": "x", "size": "1000"},
    {"prompt": "x", "size": "1000x1000"},  # 不是 16 的倍数
    {"prompt": "x", "size": "528x528", "model": "qwen-image-edit"},  # 不是 32 的倍数
    {"prompt": "x", "size": "4096x4096"},
    {"prompt": "x", "n": 9},
    {"prompt": "x", "n": True},
    {"prompt": "x", "seed": -1},
    {"prompt": "x", "seed": False},
    {"prompt": "x", "seed": 2**64},
    {"prompt": "x", "steps": 0},
    {"prompt": "x", "steps": True},
    {"prompt": "x", "response_format": "url"},
    {"prompt": "x", "model": "sdxl"},
    {"prompt": "x", "reference_images": ["/no/such.png"]},
    {"prompt": "x", "reference_images": "a.png"},
]:
    try:
        parse_request(bad)
    except ValueError:
        continue
    raise AssertionError(f"应当拒绝：{bad}")


# 内存释放行为：常驻模型清缓存不卸载；qwen-image-edit 单图挂 MemorySaver 且画完（含出错）立即卸载
class FakeImage:
    def save(self, path: Path):
        path.write_bytes(b"\x89PNG\r\n\x1a\n")


class FakeModel:
    def __init__(self, name: str):
        self.name = name
        self.prompt_cache = {"old": object()}
        self.saver_attached = False


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp)
    models_dir = root / "models"
    (models_dir / "z-image-turbo-8bit").mkdir(parents=True)
    out_dir = root / "out"
    engine = Engine(models_dir, "z-image-turbo", out_dir, idle_unload=0)
    clears = 0
    savers = 0

    def fake_clear():
        global clears
        clears += 1

    def fake_saver(model):
        global savers
        savers += 1
        model.saver_attached = True

    engine._clear_cache = fake_clear
    with (
        patch.object(server, "load_model", side_effect=lambda name, _path: FakeModel(name)),
        patch.object(server, "run_model", side_effect=lambda _n, _m, _p, _s: FakeImage()),
        patch.object(server, "attach_memory_saver", side_effect=fake_saver),
    ):
        # 1. 常驻模型（z-image-turbo）：画完保留模型，但清 prompt_cache 并释放 Metal 缓存
        engine.generate(parse_request({"prompt": "cat", "response_format": "path", "model": "z-image-turbo"}))
        assert engine.loaded == "z-image-turbo"
        assert engine._model.prompt_cache == {}
        assert clears == 1 and savers == 0

        # 2. 切到一个目录不存在的 qwen-image-edit：不误卸已加载的 z-image-turbo
        try:
            engine.generate(parse_request({"prompt": "cat", "response_format": "path", "model": "qwen-image-edit"}))
            raise AssertionError("缺失模型目录应当报错")
        except ValueError:
            pass
        assert engine.loaded == "z-image-turbo", "切到未下载模型时不应卸载原模型"

        # 3. qwen-image-edit（单图）：先卸旧模型，挂 MemorySaver，画完立即卸载
        (models_dir / "qwen-image-2.1-turbo-edit-8bit").mkdir()
        clears = 0
        engine.generate(parse_request({"prompt": "cat", "response_format": "path", "model": "qwen-image-edit"}))
        assert engine.loaded is None and engine._model is None
        assert savers == 1 and clears == 2  # 卸 z-image-turbo + 卸 qwen-image-edit

    # 4. qwen-image-edit 推理中途抛错：同样必须卸载（不能留下被 MemorySaver 拆半的模型）
    with (
        patch.object(server, "load_model", side_effect=lambda name, _path: FakeModel(name)),
        patch.object(server, "run_model", side_effect=RuntimeError("boom")),
        patch.object(server, "attach_memory_saver", side_effect=fake_saver),
    ):
        try:
            engine.generate(parse_request({"prompt": "cat", "response_format": "path", "model": "qwen-image-edit"}))
            raise AssertionError("应当透传异常")
        except RuntimeError:
            pass
        assert engine.loaded is None and engine._model is None

print("ok")

# 队列满时不再提交推理任务。
with tempfile.TemporaryDirectory() as tmp:
    worker = Engine(Path(tmp), "z-image-turbo", Path(tmp), 0)
    for _ in range(3):
        assert worker._slots.acquire(blocking=False)
    try:
        worker.generate(p)
    except server.QueueFull:
        pass
    else:
        raise AssertionError("queue overflow")
    worker._slots.release()
    with patch.object(worker, "_generate", return_value=[]):
        assert worker.generate(p) == []
    worker._worker.shutdown()
