import { CSSProperties, ReactNode, useEffect, useRef, useState } from "react";
import { api, Config, ConfigPatch, GeneratedImage, ImageStatus, Role } from "./api";
import RoleEditor from "./RoleEditor";

/** 只影响界面的偏好，存在 localStorage，不进 config.toml */
export interface Prefs {
  portrait: boolean;
  gaze: boolean;
  poke: boolean;
  accent: string;
}

interface Props {
  open: boolean;
  onClose: () => void;
  prefs: Prefs;
  setPrefs: (p: Prefs) => void;
  roles: Role[];
  slug?: string;
  busy: boolean;
  onSwitch: (slug: string) => void;
  reloadRoles: () => Promise<void>;
  toast: (text: string) => void;
}

const PANES = [
  ["model", "模型"],
  ["role", "角色"],
  ["look", "立绘与外观"],
  ["image", "生图服务"],
  ["keys", "快捷键"],
  ["data", "数据"],
] as const;
type Pane = (typeof PANES)[number][0];

const ACCENTS = [
  ["#E3241B", "红"],
  ["#1F3FE0", "蓝"],
  ["#0A7D4B", "绿"],
  ["#B5179E", "品红"],
];
const BUDGET = { min: 8000, max: 64000, step: 1000, def: 24000 };

function Switch({ on, label, onChange }: { on: boolean; label: string; onChange: (on: boolean) => void }) {
  return <button className="sw" aria-pressed={on} aria-label={label} onClick={() => onChange(!on)} />;
}

function Row({ title, note, children }: { title: ReactNode; note?: ReactNode; children?: ReactNode }) {
  return (
    <div className="row">
      <div>
        <b>{title}</b>
        {note && <small>{note}</small>}
      </div>
      {children}
    </div>
  );
}

const Keys = ({ keys }: { keys: string[] }) => (
  <span className="keys">{keys.map((k) => <span className="key" key={k}>{k}</span>)}</span>
);

export default function Settings({ open, onClose, prefs, setPrefs, toast, ...roleProps }: Props) {
  const [pane, setPane] = useState<Pane>("model");
  const [cfg, setCfg] = useState<Config>();
  const fail = (e: unknown) => toast(String(e));

  // 每次打开都重读：配置文件可能在外面被改过
  useEffect(() => {
    if (open) api.getConfig().then(setCfg).catch(fail);
  }, [open]);

  const save = (patch: ConfigPatch) =>
    api.saveConfig(patch).then((c) => {
      setCfg(c);
      toast("已保存");
    }, fail);

  // 一直挂着、只是藏起来：关掉设置再打开，角色编辑器里没保存的内容还在
  return (
    <div id="settings" hidden={!open}>
      <div className="scrim" onClick={onClose} />
      <div className="win panel" role="dialog" aria-label="设置">
        <nav className="snav" aria-label="设置分类">
          <h2>SET<br />TINGS</h2>
          {PANES.map(([key, label], i) => (
            <button key={key} aria-pressed={pane === key} onClick={() => setPane(key)}>
              <span>0{i + 1}</span>{label}
            </button>
          ))}
          <div className="ver mono">YORISHIRO v0.1.0</div>
        </nav>
        <div className="sbody scroll">
          <button className="btn sclose" onClick={onClose} aria-label="关闭设置">关闭　esc</button>

          {pane === "model" && cfg && <ModelPane cfg={cfg} save={save} />}

          <section className="pane rolepane" hidden={pane !== "role"}>
            <RoleEditor toast={toast} {...roleProps} />
          </section>

          {pane === "look" && (
            <section className="pane">
              <header><h2 className="h">LOOK</h2><p>立绘怎么出现，界面用什么颜色。</p></header>
              <Row title="显示立绘" note="也可以在对话窗口右上角切换，或按 ⌘\">
                <Switch on={prefs.portrait} label="显示立绘" onChange={(portrait) => setPrefs({ ...prefs, portrait })} />
              </Row>
              <Row title="视线跟随" note="眼睛跟着鼠标走">
                <Switch on={prefs.gaze} label="视线跟随" onChange={(gaze) => setPrefs({ ...prefs, gaze })} />
              </Row>
              <Row title="被戳时有反应" note="点一下立绘，会换个表情">
                <Switch on={prefs.poke} label="被戳时有反应" onChange={(poke) => setPrefs({ ...prefs, poke })} />
              </Row>
              <Row title="强调色" note="只用在主按钮、指示灯和眼睛上">
                <div style={{ display: "flex", gap: 8 }}>
                  {ACCENTS.map(([color, name]) => (
                    <button
                      key={color}
                      className="swatch"
                      aria-pressed={prefs.accent === color}
                      aria-label={name}
                      style={{ background: color }}
                      onClick={() => setPrefs({ ...prefs, accent: color })}
                    />
                  ))}
                </div>
              </Row>
            </section>
          )}

          {pane === "image" && cfg && <ImagePane cfg={cfg} save={save} active={open} />}

          {pane === "keys" && (
            <section className="pane">
              <header><h2 className="h">KEYS</h2><p>在应用窗口里生效。</p></header>
              <Row title="显示 / 隐藏立绘"><Keys keys={["⌘", "\\"]} /></Row>
              <Row title="切换角色" note="换到下一个角色"><Keys keys={["⌘", "K"]} /></Row>
              <Row title="打开 / 关闭设置"><Keys keys={["⌘", ","]} /></Row>
              <Row title="保存角色文件" note="在角色编辑器里"><Keys keys={["⌘", "S"]} /></Row>
            </section>
          )}

          {pane === "data" && (
            <section className="pane">
              <header><h2 className="h">DATA</h2><p>对话、角色和配置都在本机，不上传。</p></header>
              <Row
                title="数据目录"
                note={<span style={{ fontFamily: "var(--mono)" }}>config.toml · roles/ · yorishiro.db</span>}
              >
                <button className="btn" onClick={() => api.openDataDir().catch(fail)}>在访达中显示</button>
              </Row>
            </section>
          )}
        </div>
      </div>
    </div>
  );
}

type Save = (patch: ConfigPatch) => Promise<void>;

/** 地址是不是指向本机。空地址按本机算（沿用上面的配置） */
function isLocal(url: string) {
  if (!url.trim()) return true;
  try {
    return ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"].includes(new URL(url).hostname);
  } catch {
    return true;
  }
}

function ModelPane({ cfg, save }: { cfg: Config; save: Save }) {
  const url = useRef<HTMLInputElement>(null);
  const model = useRef<HTMLInputElement>(null);
  const key = useRef<HTMLInputElement>(null);
  const [reveal, setReveal] = useState(false);
  const [budget, setBudget] = useState(cfg.history_budget);
  const [test, setTest] = useState<{ state: "idle" | "busy" | "ok" | "fail"; text: string }>({
    state: "idle",
    text: "还没测过",
  });
  const frac = (v: number) => Math.min(1, Math.max(0, (v - BUDGET.min) / (BUDGET.max - BUDGET.min)));
  // 失去焦点时，值变了才保存
  const onBlur = (field: "base_url" | "model" | "api_key") => (e: React.FocusEvent<HTMLInputElement>) => {
    if (e.target.value !== cfg[field]) save({ [field]: e.target.value });
  };
  const commitBudget = (v = budget) => v !== cfg.history_budget && save({ history_budget: v });
  const agentBlur = (field: "base_url" | "model" | "api_key") => (e: React.FocusEvent<HTMLInputElement>) => {
    if (e.target.value !== cfg.agent[field]) save({ [`agent_${field}`]: e.target.value });
  };
  const remote = [cfg.base_url, cfg.agent.model ? cfg.agent.base_url : ""].filter((u) => !isLocal(u));

  async function runTest() {
    setTest({ state: "busy", text: "连接中…" });
    try {
      // 用输入框里当前的值，不要求先保存
      await api.testConnection(url.current!.value, model.current!.value, key.current!.value);
      setTest({ state: "ok", text: "已连通" });
    } catch (e) {
      setTest({ state: "fail", text: String(e) });
    }
  }

  return (
    <section className="pane">
      <header><h2 className="h">MODEL</h2><p>对话用的模型。任何 OpenAI 兼容接口都可以，改完直接生效。</p></header>
      <div className="stack">
        <div className="field">
          <label htmlFor="a-url">BASE URL</label>
          <div className="in"><input id="a-url" ref={url} defaultValue={cfg.base_url} onBlur={onBlur("base_url")} spellCheck={false} /></div>
        </div>
        <div className="two">
          <div className="field">
            <label htmlFor="a-model">MODEL</label>
            <div className="in"><input id="a-model" ref={model} defaultValue={cfg.model} placeholder="必填" onBlur={onBlur("model")} spellCheck={false} /></div>
          </div>
          <div className="field">
            <label htmlFor="a-key">API KEY</label>
            <div className="in">
              <input id="a-key" ref={key} type={reveal ? "text" : "password"} defaultValue={cfg.api_key} placeholder="本地模型可留空" onBlur={onBlur("api_key")} />
              <button type="button" onClick={() => setReveal(!reveal)}>{reveal ? "隐藏" : "显示"}</button>
            </div>
          </div>
        </div>
      </div>
      <Row
        title="测试连接"
        note={
          <span className="test-out">
            {test.state !== "idle" && (
              <i className={test.state === "busy" ? "led on" : "led"} style={test.state === "ok" ? { background: "var(--ink)" } : undefined} />
            )}{" "}
            {test.text}
          </span>
        }
      >
        <button className="btn ink" disabled={test.state === "busy"} onClick={runTest}>测试</button>
      </Row>
      <div className="row" style={{ display: "block" }}>
        <div className="budget-head">
          <div><b>历史预算</b><small>每次发给模型的历史原文上限。</small></div>
          <div className="budget-num"><b>{budget}</b><span className="mono">TOKENS</span></div>
        </div>
        <div className="meter" style={{ "--f": frac(budget), "--d": frac(BUDGET.def) } as CSSProperties}>
          <div className="meter-dots" /><div className="meter-fill" /><i className="meter-def" />
          <input
            type="range"
            min={BUDGET.min}
            max={BUDGET.max}
            step={BUDGET.step}
            value={budget}
            aria-label="历史预算"
            onChange={(e) => setBudget(+e.target.value)}
            // 松手或按完键才保存，拖动过程中不写盘
            onPointerUp={() => commitBudget()}
            onKeyUp={() => commitBudget()}
          />
        </div>
        <div className="meter-scale mono">
          <span>8K · 人设更稳</span>
          {budget !== BUDGET.def && (
            <button type="button" onClick={() => { setBudget(BUDGET.def); commitBudget(BUDGET.def); }}>恢复默认 24K</button>
          )}
          <span>记得更久 · 64K</span>
        </div>
      </div>

      <header style={{ marginTop: 26 }}>
        <h2 className="h">TOOLS</h2>
        <p>角色办事时用的模型和能碰的范围。办事模型不填，就由上面的对话模型自己办。</p>
      </header>
      <div className="stack">
        <div className="field">
          <label htmlFor="g-url">办事模型 · BASE URL</label>
          <div className="in"><input id="g-url" defaultValue={cfg.agent.base_url} placeholder="留空则和对话模型用同一个地址" onBlur={agentBlur("base_url")} spellCheck={false} /></div>
        </div>
        <div className="two">
          <div className="field">
            <label htmlFor="g-model">办事模型 · MODEL</label>
            <div className="in"><input id="g-model" defaultValue={cfg.agent.model} placeholder="留空则不单独配" onBlur={agentBlur("model")} spellCheck={false} /></div>
          </div>
          <div className="field">
            <label htmlFor="g-key">办事模型 · API KEY</label>
            <div className="in"><input id="g-key" type="password" defaultValue={cfg.agent.api_key} onBlur={agentBlur("api_key")} /></div>
          </div>
        </div>
        <div className="field">
          <label htmlFor="g-dirs">允许读取的目录（一行一个）</label>
          <textarea
            id="g-dirs"
            rows={3}
            spellCheck={false}
            defaultValue={cfg.agent.allowed_dirs.join("\n")}
            placeholder={"留空则角色不能读任何文件\n~/Documents/notes"}
            onBlur={(e) => {
              const dirs = e.target.value.split("\n").map((l) => l.trim()).filter(Boolean);
              if (dirs.join("\n") !== cfg.agent.allowed_dirs.join("\n")) save({ agent_allowed_dirs: dirs });
            }}
          />
        </div>
      </div>
      {remote.length > 0 && (
        <p className="notice">
          <b>不在本机：</b>对话内容和工具读到的东西（文件、网页）会发到 {remote.join("、")}。
        </p>
      )}
    </section>
  );
}

function ImagePane({ cfg, save, active }: { cfg: Config; save: Save; active: boolean }) {
  const [status, setStatus] = useState<ImageStatus>();
  const [acting, setActing] = useState(false);
  const [prompt, setPrompt] = useState("");
  const [drawing, setDrawing] = useState(false);
  const [image, setImage] = useState<GeneratedImage>();
  const [error, setError] = useState<string>();

  // 只在这一页开着的时候轮询状态
  useEffect(() => {
    if (!active) return;
    const refresh = () => api.imageStatus().then(setStatus, (e) => setError(String(e)));
    refresh();
    const t = setInterval(refresh, 2000);
    return () => clearInterval(t);
  }, [active]);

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
      <header><h2 className="h">IMAGE</h2><p>本机的生图服务，用来画立绘。一张大约 20–30 秒。</p></header>
      <Row
        title={<><i className={running || status?.state === "starting" ? "led on" : "led"} />　{text}</>}
        note={external ? "不是本应用拉起的，这里不能停" : status?.state === "stopped" && status.error ? status.error : "由本应用拉起，退出时一起停掉"}
      >
        <button className="btn ink" disabled={acting || external || status?.state === "starting"} onClick={toggle}>
          {running ? "停止" : "启动"}
        </button>
      </Row>
      <Row title="需要时自动启动" note="生图时服务没在跑就先拉起">
        <Switch on={cfg.image.autostart} label="需要时自动启动" onChange={(on) => save({ image_autostart: on })} />
      </Row>
      <div className="stack" style={{ marginTop: 14 }}>
        <div className="field">
          <label htmlFor="a-img">URL</label>
          <div className="in">
            <input id="a-img" defaultValue={cfg.image.url} spellCheck={false} onBlur={(e) => e.target.value !== cfg.image.url && save({ image_url: e.target.value })} />
          </div>
        </div>
        <form className="field" onSubmit={draw}>
          <label htmlFor="a-try">试画一张</label>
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
