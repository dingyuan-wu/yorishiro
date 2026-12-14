import { useEffect, useState } from "react";
import { api, Config, GeneratedImage, ImageStatus } from "./api";
import { Switch, Row, Save } from "./SettingFields";

// 和 mflux-server 的 MODELS 对应
const IMAGE_MODELS = [
  ["z-image-turbo", "Z-Image Turbo", "最快，不能用参考图"],
  ["flux3-klein", "FLUX 3 Image Klein", "能照着参考图画"],
  ["qwen-image-edit", "Qwen-Image 2.1 Turbo Edit", "能照着参考图画，改图更准，慢一些"],
] as const;

// 云端模型，和 core 里 image::API_MODELS 对应。价格是 APIMart 金卡价，以实际扣费为准
const API_IMAGE_MODELS = [
  ["gemini-nano-banana-2.1-ext", "Nano Banana 2.1", "Google，改图和角色一致性好；1K $0.012 / 2K $0.014 / 4K $0.018 一张"],
  ["gpt-image-2-ext", "GPT Image 2", "OpenAI，最听提示词的话；1K $0.0085 / 2K $0.015 / 4K $0.022 一张"],
  ["seedream-5-5", "Seedream 5.5", "字节，最多 10 张参考图，中文好；1K $0.016 / 2K $0.028 / 4K $0.063 一张"],
] as const;

// 和 core 里 image::RESOLUTIONS 对应
const IMAGE_RESOLUTIONS = ["1K", "2K", "4K"] as const;

// 和 core 里 image::SIZES 对应
const IMAGE_SIZES = [
  ["1024x1024", "方形 1:1"],
  ["832x1216", "竖 2:3"],
  ["768x1344", "竖 9:16"],
  ["1216x832", "横 3:2"],
  ["1344x768", "横 16:9"],
] as const;

export function ImagePane({ cfg, save, active }: { cfg: Config; save: Save; active: boolean }) {
  const [status, setStatus] = useState<ImageStatus>();
  const [acting, setActing] = useState(false);
  const [prompt, setPrompt] = useState("");
  const [drawing, setDrawing] = useState(false);
  const [image, setImage] = useState<GeneratedImage>();
  const [error, setError] = useState<string>();
  const [showKey, setShowKey] = useState(false);
  const [localUrl, setLocalUrl] = useState(cfg.image.url);
  const [apiKey, setApiKey] = useState(cfg.image.api_key);
  const [apiUrl, setApiUrl] = useState(cfg.image.api_url);
  useEffect(() => setLocalUrl(cfg.image.url), [cfg.image.url]);
  useEffect(() => setApiKey(cfg.image.api_key), [cfg.image.api_key]);
  useEffect(() => setApiUrl(cfg.image.api_url), [cfg.image.api_url]);
  const cloud = API_IMAGE_MODELS.find((m) => m[0] === cfg.image.model);
  const local = IMAGE_MODELS.find((m) => m[0] === cfg.image.local_model);

  // 只在这一页开着的时候串行轮询状态，避免慢请求堆积
  useEffect(() => {
    if (!active) return;
    let live = true;
    let timer = 0;
    const poll = () => {
      api.imageStatus().then(
        (s) => {
          if (!live) return;
          setStatus(s);
          setError(undefined);
        },
        (e) => {
          if (live) setError(String(e));
        },
      ).finally(() => {
        if (live) timer = window.setTimeout(poll, 2000);
      });
    };
    poll();
    return () => {
      live = false;
      clearTimeout(timer);
    };
  }, [active]);

  const hasKey = cfg.image.api_key.trim() !== "";
  const running = status?.state === "running";
  const external = status?.state === "running" && !status.managed;
  const text = !status ? "检查中…" : status.state === "stopped" ? "已停止" : status.state === "starting" ? "启动中…" : external ? "外部运行" : "运行中";

  async function toggle() {
    setActing(true);
    setError(undefined);
    try {
      await (running ? api.imageStop() : api.imageStart());
      setStatus(await api.imageStatus());
    } catch (e) {
      setError(String(e));
    } finally {
      setActing(false);
    }
  }
  async function draw(e: React.FormEvent) {
    e.preventDefault();
    if (!prompt.trim() || drawing) return;
    setDrawing(true);
    setError(undefined);
    try {
      setImage((await api.generateImage(prompt, "512x512"))[0]);
    } catch (e) {
      setError(String(e));
    } finally {
      setDrawing(false);
    }
  }

  return (
    <section className="pane">
      <header><h2 className="h">IMAGE</h2><p>本机模型和 APIMart 云端可以都配好，画图时用这里选的默认模型。</p></header>
      <Row
        title="默认模型"
        note={
          cloud
            ? `${cloud[2]}。走 APIMart 云端${hasKey ? "" : "，但下面还没填 APIMART KEY，现在画不了"}`
            : "走本机服务，用下面「本机服务」里选的模型"
        }
      >
        <select className="model-pick" value={cfg.image.model} aria-label="默认生图模型" onChange={(e) => save({ image_model: e.target.value })}>
          <option value="local">本机 · {local?.[1] ?? cfg.image.local_model}</option>
          <optgroup label="云端 · APIMart">{API_IMAGE_MODELS.map(([id, name]) => <option key={id} value={id}>{name}</option>)}</optgroup>
        </select>
      </Row>
      <Row title="默认规格" note="画图时默认用这个，确认卡片上可以临时换">
        <select className="model-pick" value={cfg.image.size} aria-label="默认规格" onChange={(e) => save({ image_size: e.target.value })}>
          {IMAGE_SIZES.map(([v, name]) => <option key={v} value={v}>{name}（{v}）</option>)}
        </select>
      </Row>
      <Row title="清晰度" note="只对云端模型生效；确认卡片上可以临时换。4K 更贵也更慢">
        <div className="seg">
          {IMAGE_RESOLUTIONS.map((r) => (
            <button key={r} type="button" aria-pressed={cfg.image.resolution === r} onClick={() => save({ image_resolution: r })}>{r}</button>
          ))}
        </div>
      </Row>

      <p className="mono" style={{ margin: "26px 0 4px" }}>本机服务</p>
      <Row
        title={<><i className={running || status?.state === "starting" ? "led on" : "led"} />　{text}</>}
        note={external ? "不是本应用拉起的，这里不能停" : status?.state === "stopped" && status.error ? status.error : "由本应用拉起，退出时一起停掉。一张大约 20–30 秒"}
      >
        <button className="btn ink" disabled={acting || external || status?.state === "starting"} onClick={toggle}>
          {running ? "停止" : "启动"}
        </button>
      </Row>
      <Row title="模型" note={`${local?.[2] ?? ""}。一次只加载一个，换了之后下一张图会先卸载旧的再加载`}>
        <select className="model-pick" value={cfg.image.local_model} aria-label="本机生图模型" onChange={(e) => save({ image_local_model: e.target.value })}>
          {IMAGE_MODELS.map(([id, name]) => <option key={id} value={id}>{name}</option>)}
        </select>
      </Row>
      <Row title="需要时自动启动" note="用本机模型画图时，服务没在跑就先拉起">
        <Switch on={cfg.image.autostart} label="需要时自动启动" onChange={(on) => save({ image_autostart: on })} />
      </Row>
      <div className="stack" style={{ marginTop: 14 }}>
        <div className="field">
          <label htmlFor="a-img">URL</label>
          <div className="in">
            <input id="a-img" value={localUrl} spellCheck={false} onChange={(e) => setLocalUrl(e.target.value)} onBlur={(e) => e.target.value !== cfg.image.url && save({ image_url: e.target.value })} />
          </div>
        </div>
      </div>

      <p className="mono" style={{ margin: "26px 0 4px" }}>APIMART 云端</p>
      <Row
        title={<><i className={hasKey ? "led on" : "led"} />　{hasKey ? "已填 Key" : "还没填 Key"}</>}
        note="Key 在 apimart.ai/keys 创建，只存在本机的 config.yaml。按张计费，价格见默认模型下拉里各模型的说明。用云端模型画图时，提示词、你发的图和角色参考图会发给 APIMart 和模型厂商"
      />
      <div className="stack" style={{ marginTop: 14 }}>
        <div className="field">
          <label htmlFor="a-img-key">APIMART KEY</label>
          <div className="in">
            <input
              id="a-img-key"
              type={showKey ? "text" : "password"}
              value={apiKey}
              placeholder="sk-..."
              spellCheck={false}
              onChange={(e) => setApiKey(e.target.value)}
              onBlur={(e) => e.target.value.trim() !== cfg.image.api_key && save({ image_api_key: e.target.value.trim(), image_key_endpoint: apiUrl.trim() })}
            />
            <button type="button" onClick={() => setShowKey((v) => !v)}>{showKey ? "隐藏" : "显示"}</button>
          </div>
        </div>
        <div className="field">
          <label htmlFor="a-img-api">接口地址（更换后需重新填写密钥）</label>
          <div className="in">
            <input id="a-img-api" value={apiUrl} spellCheck={false} onChange={(e) => { setApiUrl(e.target.value); setApiKey(""); }} onBlur={(e) => e.target.value.trim() !== cfg.image.api_url && save({ image_api_url: e.target.value.trim() })} />
          </div>
        </div>
      </div>

      <div className="stack" style={{ marginTop: 26 }}>
        <form className="field" onSubmit={draw}>
          <label htmlFor="a-try">试画一张（用默认模型）</label>
          <div className="in">
            <input id="a-try" value={prompt} placeholder="英文提示词效果更好" onChange={(e) => setPrompt(e.target.value)} />
            <button disabled={drawing}>{drawing ? "生成中…" : "生成"}</button>
          </div>
        </form>
      </div>
      {error && <p className="err-line" style={{ maxWidth: "none" }}>{error}</p>}
      {image && <img className="try-img" src={`data:image/png;base64,${image.b64}`} alt={prompt} title={image.path} />}
    </section>
  );
}
