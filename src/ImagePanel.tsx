import { useEffect, useState } from "react";
import { api, GeneratedImage, ImageStatus } from "./api";

function describe(s: ImageStatus | undefined): { text: string; tone: "off" | "busy" | "on" } {
  if (!s) return { text: "检查中…", tone: "busy" };
  switch (s.state) {
    case "stopped":
      return { text: "已停止", tone: "off" };
    case "starting":
      return { text: "启动中…", tone: "busy" };
    case "running":
      return { text: s.managed ? "运行中" : "外部运行", tone: "on" };
  }
}

/** 侧栏底部：生图服务的状态、启停，以及一个试画框。 */
export default function ImagePanel() {
  const [status, setStatus] = useState<ImageStatus>();
  const [busy, setBusy] = useState(false); // 启动 / 停止进行中
  const [prompt, setPrompt] = useState("");
  const [drawing, setDrawing] = useState(false);
  const [image, setImage] = useState<GeneratedImage>();
  const [error, setError] = useState<string>();

  const refresh = () => api.imageStatus().then(setStatus).catch((e) => setError(String(e)));

  // 启动中或生成中轮询快一些
  const fast = status?.state === "starting" || drawing;
  useEffect(() => {
    refresh();
    const t = setInterval(refresh, fast ? 1000 : 3000);
    return () => clearInterval(t);
  }, [fast]);

  async function act(fn: () => Promise<void>) {
    setBusy(true);
    setError(undefined);
    try {
      await fn();
    } catch (e) {
      setError(String(e));
    } finally {
      await refresh();
      setBusy(false);
    }
  }

  async function draw() {
    const text = prompt.trim();
    if (!text || drawing) return;
    setDrawing(true);
    setError(undefined);
    try {
      const [img] = await api.generateImage(text, "832x1216");
      setImage(img);
    } catch (e) {
      setError(String(e));
    } finally {
      setDrawing(false);
      refresh();
    }
  }

  const { text, tone } = describe(status);
  const stoppedError = status?.state === "stopped" ? status.error : null;

  return (
    <section className="image-panel">
      <div className="image-status">
        <span className={`dot ${tone}`} />
        <span className="label" title={status?.state === "running" && !status.managed ? "不是本应用拉起的，在应用里不能停止" : undefined}>
          生图 · {text}
        </span>
        {status?.state === "stopped" && (
          <button disabled={busy} onClick={() => act(api.imageStart)}>
            启动
          </button>
        )}
        {status?.state === "running" && status.managed && (
          <button disabled={busy || drawing} onClick={() => act(api.imageStop)}>
            停止
          </button>
        )}
      </div>
      {status?.state === "running" && (
        <div className="hint">{status.model_loaded ? "模型已加载" : "模型未加载，首次生图时加载"}</div>
      )}

      <input
        value={prompt}
        placeholder="描述想要的画面，回车生成"
        disabled={drawing}
        onChange={(e) => setPrompt(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Enter" && !e.nativeEvent.isComposing) draw();
        }}
      />
      {drawing && <div className="hint">生成中，约 20–30 秒…</div>}
      {(error || stoppedError) && <div className="hint error-text">{error ?? stoppedError}</div>}
      {image && !drawing && (
        <img
          className="thumb"
          src={`data:image/png;base64,${image.b64}`}
          title={`${image.path}\nseed ${image.seed}`}
          alt={prompt}
        />
      )}
    </section>
  );
}
