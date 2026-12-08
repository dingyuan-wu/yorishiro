"""请求解析的自检，不需要模型：uv run python test_server.py"""

from server import parse_request

p = parse_request({"prompt": " 猫 ", "size": "832x1216", "n": 2, "seed": 7})
assert (p.prompt, p.width, p.height, p.n, p.seed, p.steps, p.b64, p.model, p.refs) == ("猫", 832, 1216, 2, 7, None, True, None, ())

p = parse_request({"prompt": "x", "response_format": "path", "steps": 4, "model": "flux3-klein", "reference_images": [__file__]})
assert (p.width, p.height, p.n, p.seed, p.steps, p.b64, p.model, p.refs) == (1024, 1024, 1, None, 4, False, "flux3-klein", (__file__,))

for bad in [
    {},
    {"prompt": "  "},
    {"prompt": "x", "size": "1000"},
    {"prompt": "x", "size": "1000x1000"},  # 不是 16 的倍数
    {"prompt": "x", "size": "4096x4096"},
    {"prompt": "x", "n": 9},
    {"prompt": "x", "seed": -1},
    {"prompt": "x", "steps": 0},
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

print("ok")
