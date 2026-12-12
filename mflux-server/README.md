# mflux-server

Yorishiro 的本地图像生成服务：用 [mflux](https://github.com/mflux-community/mflux)（Apple MLX）跑本地模型，模型常驻内存，接口兼容 OpenAI 的 `POST /v1/images/generations`。

| `model` | 目录（在 `--models-dir` 下） | 参考图 | 默认步数 |
|---|---|---|---|
| `z-image-turbo` | `z-image-turbo-8bit` | 不支持，传了会忽略 | 9 |
| `flux3-klein` | `flux3-image-klein-8bit` | 支持 | 16 |
| `qwen-image-edit` | `qwen-image-2.1-turbo-edit-8bit` | 支持 | 8 |

同一时间只加载一个模型：请求里的 `model` 和已加载的不同，就先卸载旧的再加载新的（几秒）。应用在设置页「生图服务」里选模型，每次请求都带上。

- 只监听 `127.0.0.1`，不做鉴权。
- 第一次请求时加载模型；每次出图后立刻清理 MLX Metal 缓存。`z-image-turbo` / `flux3-klein` 常驻并在空闲超过 `--idle-unload` 秒（默认 600）后自动卸载；体积较大的 `qwen-image-edit`（17 GB）每次画完立即卸载以腾出内存给本机 LLM，下次请求再加载（约 4 秒）。
- 一次只生成一张，并发请求排队。
- 图片一律存到 `--output-dir`（默认 `~/.yorishiro/images`，和应用的数据放在一起），返回里带 `path`。

## 准备

需要 [uv](https://github.com/astral-sh/uv) 和一份 mflux 格式的模型。默认读 `~/models/mflux/z-image-turbo-8bit`，没有的话先生成：

```bash
uv tool install mflux --index-url https://pypi.tuna.tsinghua.edu.cn/simple
mflux-save --model <Tongyi-MAI/Z-Image-Turbo 原版目录> --base-model z-image-turbo -q 8 \
  --path ~/models/mflux/z-image-turbo-8bit
```

`pyproject.toml` 已配置清华 PyPI 镜像，首次 `uv run` 会自动建好 `.venv`。

## 运行

```bash
uv run server.py                 # 默认 8188 端口
uv run server.py --preload       # 启动时就加载模型
uv run server.py --idle-unload 0 # 从不卸载
uv run python test_server.py     # 请求解析自检，不需要模型
```

| 参数 | 默认值 | 说明 |
|---|---|---|
| `--port` | `8188` | 监听端口 |
| `--models-dir` | `~/models/mflux` | 各模型目录所在的地方 |
| `--model` | `z-image-turbo` | 请求里没写 `model` 时用的模型 |
| `--output-dir` | `~/.yorishiro/images` | 图片保存目录 |
| `--idle-unload` | `600` | 空闲多少秒后卸载模型，`0` 表示不卸载 |
| `--preload` | 关 | 启动时立即加载模型 |

## 接口

### `GET /health`

```json
{"status": "ok", "model": "flux3-klein", "model_loaded": true}
```

### `POST /v1/images/generations`

| 字段 | 类型 | 默认 | 说明 |
|---|---|---|---|
| `prompt` | string | 必填 | 提示词，中英文都可以 |
| `size` | string | `"1024x1024"` | `WxH`，宽高 256–2048 且为 16 的倍数 |
| `n` | int | `1` | 1–4 张，seed 依次加 1 |
| `model` | string | `--model` | 见上表 |
| `reference_images` | string[] | 无 | 扩展字段，参考图的本机路径，最多 4 张 |
| `seed` | int | 随机 | 扩展字段，固定后可复现 |
| `steps` | int | 按模型 | 扩展字段，1–50 |
| `response_format` | string | `"b64_json"` | `b64_json` 额外返回图片的 base64；`path` 只返回本地路径 |

```bash
curl -s localhost:8188/v1/images/generations -H 'Content-Type: application/json' \
  -d '{"prompt":"樱花树下的少女，动漫风格","size":"832x1216","seed":42,"response_format":"path"}'
```

```json
{"created": 1796287974, "data": [{"path": "/Users/you/.yorishiro/images/20261203-165253-42.png", "seed": 42, "revised_prompt": "樱花树下的少女，动漫风格"}]}
```

出错时返回 OpenAI 风格的 `{"error": {"message": "...", "type": "..."}}`：参数不合法 400，生成失败 500。

**Tauri 端**：前端拿到 `path` 后用 `convertFileSrc(path)` 显示，需要在 capability 里放开 `~/.yorishiro/images` 的读取权限；`b64_json` 适合不想开放文件权限的场景。

## 实测（M5 Max，8-bit 模型）

| 场景 | 耗时 |
|---|---|
| 加载模型（文件已在系统缓存） | 0.4–6 秒 |
| 832×1216，9 步，单张 | 18–30 秒，随机器负载浮动；同参数命令行也是这个速度 |
| 内存峰值 | 约 7.5 GB |

## 由 Yorishiro 管理（默认）

Yorishiro 应用把本服务当作后台进程管理：侧栏底部显示状态、可启动 / 停止；生图时服务没在跑会自动拉起；退出应用时停掉。配置见仓库根目录 README 的「生图」一节，实现见 `crates/core/src/image.rs`。一般不需要下面的 launchd。

## 常驻后台（launchd，可选）

想让服务独立于应用一直运行（例如给多个工具共用）时才用。这时应用会显示「外部运行」，不会去停它。

```bash
D=$(pwd)   # 在 mflux-server 目录下执行
sed -e "s#__PROJECT_DIR__#$D#g" -e "s#__HOME__#$HOME#g" com.yorishiro.mflux-server.plist \
  > ~/Library/LaunchAgents/com.yorishiro.mflux-server.plist
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/com.yorishiro.mflux-server.plist

# 查看日志 / 重启 / 卸载
tail -f ~/Library/Logs/mflux-server.log
launchctl kickstart -k gui/$(id -u)/com.yorishiro.mflux-server
launchctl bootout gui/$(id -u)/com.yorishiro.mflux-server
```

登录后自动启动，崩溃会被拉起（`KeepAlive`）。uv 的路径写死为 `/opt/homebrew/bin/uv`，不同的话改 plist。

## 注意

- MLX 的 stream 绑定线程：模型在哪个线程加载就只能在哪个线程用。所以加载、生成、卸载都放在同一个工作线程里执行（见 `Engine`），不要在 HTTP 处理线程里直接调用模型。
- 加别的 mflux 模型：在 `MODELS` 里加一行，`load_model` / `run_model` 里写上它的加载和调用方式；Rust 端 `image::takes_refs` 和设置页的 `IMAGE_MODELS` 跟着改。
