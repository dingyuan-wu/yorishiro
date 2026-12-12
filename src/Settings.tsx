import { CSSProperties, memo, ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { api, ChronicleEntry, Config, ConfigPatch, DataOverview, McpServer, GeneratedImage, ImageStatus, Model, Role, RoleData } from "./api";
import { useAvatars } from "./avatars";
import RoleEditor, { useArmed } from "./RoleEditor";

/** 只影响界面的偏好，存在 localStorage，不进 config.yaml */
export interface Prefs {
  portrait: boolean;
  gaze: boolean;
  poke: boolean;
  /** 对话里的图片只显示占位条，点开才看 */
  foldImages?: boolean;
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
  /** 正在回复中的角色，用于精确禁用对应角色的清空/重置按钮 */
  replying?: string;
  onSwitch: (slug: string) => void;
  /** 当前角色的对话被清空了 */
  onReset: () => void;
  reloadRoles: () => Promise<void>;
  toast: (text: string) => void;
}

const PANES = [
  ["model", "模型"],
  ["role", "角色"],
  ["me", "关于你"],
  ["look", "立绘与外观"],
  ["image", "生图服务"],
  ["mcp", "外部工具"],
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

const Settings = memo(function Settings({ open, onClose, prefs, setPrefs, toast, onReset, replying, ...roleProps }: Props) {
  const [pane, setPane] = useState<Pane>("model");
  const [cfg, setCfg] = useState<Config>();
  const fail = useCallback((e: unknown) => toast(String(e)), [toast]);

  // 每次打开都重读：配置文件可能在外面被改过。焦点移进设置里，不然还停在下面的输入框，接着打字回车就发出去了
  const dialog = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    let active = true;
    api.getConfig().then((c) => active && setCfg(c)).catch((e) => active && fail(e));
    dialog.current?.focus();
    return () => {
      active = false;
    };
  }, [open, fail]);

  /** 保存成功返回 true；失败时提示原因并返回 false，调用方据此决定要不要收起表单 */
  const save = (patch: ConfigPatch) =>
    api.saveConfig(patch).then(
      (c) => {
        setCfg(c);
        toast("已保存");
        return true;
      },
      (e) => {
        fail(e);
        return false;
      },
    );

  // 一直挂着、只是藏起来：关掉设置再打开，角色编辑器里没保存的内容还在
  return (
    <div id="settings" hidden={!open}>
      <div className="scrim" onClick={onClose} />
      <div className="win panel" role="dialog" aria-modal="true" aria-label="设置" tabIndex={-1} ref={dialog}>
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
              <Row title="折叠对话里的图片" note="打开后图片默认折叠。对话里每张图都能单独点开、收起">
                <Switch on={!!prefs.foldImages} label="折叠对话里的图片" onChange={(foldImages) => setPrefs({ ...prefs, foldImages })} />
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

          {pane === "mcp" && cfg && <McpPane cfg={cfg} save={save} fail={fail} active={open} />}

          {pane === "keys" && (
            <section className="pane">
              <header><h2 className="h">KEYS</h2><p>在应用窗口里生效。</p></header>
              <Row title="显示 / 隐藏立绘"><Keys keys={["⌘", "\\"]} /></Row>
              <Row title="切换角色" note="换到下一个角色"><Keys keys={["⌘", "K"]} /></Row>
              <Row title="打开 / 关闭设置"><Keys keys={["⌘", ","]} /></Row>
              <Row title="保存角色文件" note="在角色编辑器里"><Keys keys={["⌘", "S"]} /></Row>
            </section>
          )}

          {pane === "me" && <MePane fail={fail} toast={toast} active={open} />}

          {pane === "data" && <DataPane fail={fail} current={roleProps.slug} replying={replying} onReset={onReset} toast={toast} active={open} />}
        </div>
      </div>
    </div>
  );
});

export default Settings;

type Save = (patch: ConfigPatch) => Promise<boolean>;
const TOOL_LABELS: Record<string, string> = { write_file: "写文件", open: "打开网址或应用" };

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
  /** 正在编辑的列表；点「保存」才写进配置 */
  const [draft, setDraft] = useState<Model[]>(cfg.models);
  /** 展开编辑的是第几个。还没填模型名的那个默认展开 */
  const [open, setOpen] = useState<number | null>(() => {
    const i = cfg.models.findIndex((m) => !m.model);
    return i < 0 ? null : i;
  });
  const [reveal, setReveal] = useState(false);
  const [test, setTest] = useState<{ state: "idle" | "busy" | "ok" | "fail"; text: string }>({ state: "idle", text: "还没测过" });
  const [budget, setBudget] = useState(cfg.history_budget);
  const [allowedDirs, setAllowedDirs] = useState(cfg.agent.allowed_dirs.join("\n"));
  const [trustedDirs, setTrustedDirs] = useState(cfg.agent.trusted_dirs.join("\n"));
  const [armed, arm] = useArmed();
  // 别处保存了设置（同一页的开关、滑块）或外部重读配置时，同步未处于编辑态的列表与输入项
  useEffect(() => {
    if (open === null) setDraft(cfg.models);
  }, [cfg, open]);
  useEffect(() => {
    setBudget(cfg.history_budget);
  }, [cfg.history_budget]);
  const allowedKey = cfg.agent.allowed_dirs.join("\n");
  const trustedKey = cfg.agent.trusted_dirs.join("\n");
  useEffect(() => setAllowedDirs(allowedKey), [allowedKey]);
  useEffect(() => setTrustedDirs(trustedKey), [trustedKey]);

  const frac = (v: number) => Math.min(1, Math.max(0, (v - BUDGET.min) / (BUDGET.max - BUDGET.min)));
  const commitBudget = (v = budget) => v !== cfg.history_budget && save({ history_budget: v });
  const edit = (i: number, patch: Partial<Model>) => setDraft(draft.map((m, k) => (k === i ? { ...m, ...patch } : m)));
  const toggle = (i: number | null) => {
    setOpen(i);
    setDraft(cfg.models); // 换一行或收起时，没保存的改动丢掉
    setTest({ state: "idle", text: "还没测过" });
    setReveal(false);
  };

  async function commit(i: number) {
    const before = cfg.models[i]?.name;
    const name = draft[i].name.trim();
    const models = draft.map((m, k) => (k === i ? { ...m, name } : m));
    // 改了名字，引用它的地方要跟着改
    const ok = await save({
      models,
      ...(before === cfg.default_model && { default_model: name }),
      ...(before && before === cfg.agent.model && { agent_model: name }),
      ...(before && before === cfg.background_model && { background_model: name }),
    });
    // 没存成（比如重名）就留着表单，改动还在
    if (ok) setOpen(null);
  }
  async function runTest(m: Model) {
    setTest({ state: "busy", text: "连接中…" });
    try {
      // 用输入框里当前的值，不要求先保存
      await api.testConnection(m.base_url, m.model, m.api_key);
      setTest({ state: "ok", text: "已连通" });
    } catch (e) {
      setTest({ state: "fail", text: String(e) });
    }
  }
  function add() {
    setDraft([...cfg.models, { name: "", base_url: "http://localhost:11434/v1", model: "", api_key: "" }]);
    setOpen(cfg.models.length);
    setTest({ state: "idle", text: "还没测过" });
  }

  const host = (url: string) => {
    try {
      return new URL(url).host;
    } catch {
      return url || "未填地址";
    }
  };
  const remote = cfg.models.filter((m) => !isLocal(m.base_url)).map((m) => m.name);

  return (
    <section className="pane">
      <header><h2 className="h">MODELS</h2><p>可以配多个，任何 OpenAI 兼容接口都行。默认的那个是主模型，对话时可以在顶栏临时换。</p></header>
      <ul className="roles">
        {draft.map((m, i) => {
          const saved = cfg.models[i];
          const isDefault = saved?.name === cfg.default_model;
          return (
            <li key={i} className="model">
              <div className="model-row">
                <span className="av">{(m.name || "?").slice(0, 1).toUpperCase()}</span>
                <div>
                  <b>{m.name || "新模型"}</b>
                  <small>{m.model || "未填模型名"} · {host(m.base_url)}{isDefault && " · 默认"}</small>
                </div>
                {saved && !isDefault && <button className="btn" onClick={() => save({ default_model: saved.name })}>设为默认</button>}
                <button className="btn" onClick={() => toggle(open === i ? null : i)}>{open === i ? "收起" : "编辑"}</button>
                {saved && (
                  <button
                    className={armed === `m${i}` ? "btn warn" : "btn"}
                    disabled={cfg.models.length < 2}
                    onClick={() => arm(`m${i}`, () => save({ models: cfg.models.filter((_, k) => k !== i) }).then((ok) => ok && setOpen(null)))}
                  >
                    {armed === `m${i}` ? "确认删除" : "删除"}
                  </button>
                )}
              </div>
              {open === i && (
                <div className="stack model-edit">
                  <div className="two">
                    <div className="field">
                      <label htmlFor="m-name">名字</label>
                      <div className="in"><input id="m-name" value={m.name} placeholder="自己起，比如 local" onChange={(e) => edit(i, { name: e.target.value })} spellCheck={false} /></div>
                    </div>
                    <div className="field">
                      <label htmlFor="m-model">MODEL</label>
                      <div className="in"><input id="m-model" value={m.model} placeholder="服务端的模型名，必填" onChange={(e) => edit(i, { model: e.target.value })} spellCheck={false} /></div>
                    </div>
                  </div>
                  <div className="field">
                    <label htmlFor="m-url">BASE URL</label>
                    <div className="in"><input id="m-url" value={m.base_url} onChange={(e) => edit(i, { base_url: e.target.value })} spellCheck={false} /></div>
                  </div>
                  <div className="field">
                    <label htmlFor="m-key">API KEY</label>
                    <div className="in">
                      <input id="m-key" type={reveal ? "text" : "password"} value={m.api_key} placeholder="本地模型可留空" onChange={(e) => edit(i, { api_key: e.target.value })} />
                      <button type="button" onClick={() => setReveal(!reveal)}>{reveal ? "隐藏" : "显示"}</button>
                    </div>
                  </div>
                  <Row title="可以开关思考" note="本地的思考型模型打开它。对话里选中它时，模型下拉旁边会多一个「思考」开关；关着时直接回复，快很多">
                    <Switch on={!!m.thinking} label="可以开关思考" onChange={(on) => edit(i, { thinking: on })} />
                  </Row>
                  <div className="model-acts">
                    <span className="test-out">
                      {test.state !== "idle" && (
                        <i className={test.state === "busy" ? "led on" : "led"} style={test.state === "ok" ? { background: "var(--ink)" } : undefined} />
                      )}{" "}
                      {test.text}
                    </span>
                    <button className="btn" disabled={test.state === "busy"} onClick={() => runTest(m)}>测试连接</button>
                    <button className="btn pri" disabled={!m.name.trim()} onClick={() => commit(i)}>保存</button>
                  </div>
                </div>
              )}
            </li>
          );
        })}
      </ul>
      {draft.length === cfg.models.length && (
        <Row title="添加模型" note="比如再加一个云端的，用来办事或对比效果">
          <button className="btn ink" onClick={add}>添加</button>
        </Row>
      )}

      <Row title="上下文上限" note="一次发给模型的全部内容的上限，包括人设、记忆、工具说明和对话原文，按模型能装下多少来选。快到上限时自动少带对话原文">
        <div className="seg">
          {[16000, 32000, 64000, 128000].map((n) => (
            <button key={n} type="button" aria-pressed={cfg.context_limit === n} onClick={() => save({ context_limit: n })}>{n / 1000}K</button>
          ))}
        </div>
      </Row>
      <div className="row" style={{ display: "block" }}>
        <div className="budget-head">
          <div><b>对话原文上限</b><small>每轮带给模型的最近对话，只算你和她说的话。更早的会概括进摘要。调大她记得的原话更多，但本机模型更慢、人设更容易漂</small></div>
          <div className="budget-num"><b>{budget}</b><span className="mono">TOKENS · 约 {budget >= 10000 ? `${+(budget / 10000).toFixed(1)} 万` : budget} 字</span></div>
        </div>
        <div className="meter" style={{ "--f": frac(budget), "--d": frac(BUDGET.def) } as CSSProperties}>
          <div className="meter-dots" /><div className="meter-fill" /><i className="meter-def" />
          <input
            type="range"
            min={BUDGET.min}
            max={BUDGET.max}
            step={BUDGET.step}
            value={budget}
            aria-label="对话原文上限"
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

      <Row title="判断情绪" note="每句回复之后判断她的情绪，反映到立绘上。每轮多一次模型调用">
        <Switch on={cfg.judge} label="判断情绪" onChange={(on) => save({ judge: on })} />
      </Row>
      <Row title="猜你下一句" note="每句回复之后猜你接下来想说什么，显示在输入框里，按 Tab 填进去。每轮多一次模型调用">
        <Switch on={cfg.suggest} label="猜你下一句" onChange={(on) => save({ suggest: on })} />
      </Row>
      <Row title="主动开口" note="最近在聊的角色会主动找你：早上打招呼、日程开始前提醒、你停下一阵后说一句。夜里不打扰，每个角色一天最多十次。应用开着才有">
        <Switch on={cfg.greet} label="主动开口" onChange={(on) => save({ greet: on })} />
      </Row>
      <Row title="后台模型" note="摘要、整理记忆、写她的日子这些对话之外的事交给它，会读对话原文。出错时退回主模型">
        <select className="model-pick" value={cfg.background_model} aria-label="后台模型" onChange={(e) => save({ background_model: e.target.value })}>
          <option value="">跟随主模型</option>
          {cfg.models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
        </select>
      </Row>

      <header style={{ marginTop: 26 }}>
        <h2 className="h">TOOLS</h2>
        <p>角色办事时用哪个模型、能碰哪些地方。</p>
      </header>
      <Row title="办事模型" note="真正调用工具、把事办掉的模型。要不要做事由主模型在本机判断，它只拿到一段任务说明，看不到对话。不指定就用后台模型，再没有就用主模型">
        <select className="model-pick" value={cfg.agent.model} aria-label="办事模型" onChange={(e) => save({ agent_model: e.target.value })}>
          <option value="">跟随主模型</option>
          {cfg.models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
        </select>
      </Row>
      <Row title="执行命令" note="默认关闭。打开后角色可以提出要执行的命令，只读的命令（ls、cat、grep 这类）直接执行，但碰到家目录之外、点开头的文件或 Library 时照样问；其他的每一条都会先给你看原文，由你确认">
        <Switch on={cfg.agent.shell} label="允许角色提出要执行的命令" onChange={(on) => save({ agent_shell: on })} />
      </Row>
      <Row
        title="不再询问的操作"
        note={cfg.agent.auto_approve.length ? "点一下撤销，下次又会先问你" : "还没有。在确认卡片上选「以后不再问」后会出现在这里"}
      >
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", justifyContent: "flex-end" }}>
          {cfg.agent.auto_approve.map((name) => (
            <button key={name} className="btn chip" onClick={() => save({ agent_auto_approve: cfg.agent.auto_approve.filter((n) => n !== name) })}>
              {TOOL_LABELS[name] ?? name}　×
            </button>
          ))}
        </div>
      </Row>
      <div className="stack">
        <div className="field">
          <label htmlFor="g-dirs">允许读写的目录（一行一个）</label>
          <textarea
            id="g-dirs"
            rows={3}
            spellCheck={false}
            value={allowedDirs}
            placeholder={"留空则角色不能读写任何文件\n~/Documents/notes"}
            onChange={(e) => setAllowedDirs(e.target.value)}
            onBlur={(e) => {
              const dirs = e.target.value.split("\n").map((l) => l.trim()).filter(Boolean);
              if (dirs.join("\n") !== allowedKey) save({ agent_allowed_dirs: dirs });
            }}
          />
        </div>
        <div className="field">
          <label htmlFor="g-trust">完全放手的目录（一行一个）</label>
          <textarea
            id="g-trust"
            rows={3}
            spellCheck={false}
            value={trustedDirs}
            placeholder={"在这些目录里写文件不再问；cd 进去跑的命令也不问，但放在沙箱里跑：不能联网，只能写这些目录\n~/code/some-project"}
            onChange={(e) => setTrustedDirs(e.target.value)}
            onBlur={(e) => {
              const dirs = e.target.value.split("\n").map((l) => l.trim()).filter(Boolean);
              if (dirs.join("\n") !== trustedKey) save({ agent_trusted_dirs: dirs });
            }}
          />
        </div>
      </div>
      {remote.length > 0 && (
        <p className="notice">
          <b>不在本机：</b>{remote.join("、")}。用到它们时，对话内容和工具读到的东西（文件、网页）会发到对应的地址。
        </p>
      )}
    </section>
  );
}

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

function ImagePane({ cfg, save, active }: { cfg: Config; save: Save; active: boolean }) {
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
              onBlur={(e) => e.target.value.trim() !== cfg.image.api_key && save({ image_api_key: e.target.value.trim() })}
            />
            <button type="button" onClick={() => setShowKey((v) => !v)}>{showKey ? "隐藏" : "显示"}</button>
          </div>
        </div>
        <div className="field">
          <label htmlFor="a-img-api">接口地址</label>
          <div className="in">
            <input id="a-img-api" value={apiUrl} spellCheck={false} onChange={(e) => setApiUrl(e.target.value)} onBlur={(e) => e.target.value.trim() !== cfg.image.api_url && save({ image_api_url: e.target.value.trim() })} />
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

const size = (bytes: number) =>
  bytes >= 1 << 30 ? `${(bytes / (1 << 30)).toFixed(1)} GB` : bytes >= 1 << 20 ? `${(bytes / (1 << 20)).toFixed(1)} MB` : `${Math.max(bytes ? 1 : 0, Math.round(bytes / 1024))} KB`;
/** 占用条里各段的颜色，和 parts 的顺序对应。图例里同时写了名字和大小，不只靠颜色区分 */
const REPEATS: Record<string, string> = { hourly: "每小时", daily: "每天", weekly: "每周" };
const PART_COLORS = ["var(--ink)", "var(--red)", "#1F3FE0", "#0A7D4B", "#B5179E", "#9A9A94"];

/** 数据页：数据目录里有什么、各占多少，记忆和技能的内容。每次打开重新读。 */
/** 用户档案：一段自己写的话，所有角色每轮都能看到 */
function MePane({ fail, toast, active }: { fail: (e: unknown) => void; toast: (text: string) => void; active: boolean }) {
  const [text, setText] = useState("");
  const [saved, setSaved] = useState("");
  const dirtyRef = useRef(false);
  dirtyRef.current = text !== saved;
  useEffect(() => {
    if (!active) return;
    let live = true;
    api.userProfile().then((t) => {
      if (!live) return;
      setSaved(t);
      if (!dirtyRef.current) setText(t);
    }).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [active, fail]);
  return (
    <section className="pane">
      <header><h2 className="h">YOU</h2><p>写下你是谁：怎么称呼你、长什么样、做什么、喜欢什么。所有角色共用，每一轮都会整份发给模型，所以别太长，也别写不想发出去的东西。</p></header>
      <div className="field">
        <textarea className="me-text" rows={16} maxLength={4000} value={text} aria-label="关于你" placeholder={"比如：\n名字，希望被怎么叫\n年龄、身高、发型、平时穿什么\n做什么工作，几点上下班\n喜欢什么，不喜欢什么"} onChange={(e) => setText(e.target.value)} />
      </div>
      <div className="me-foot">
        <small>{text.length} / 4000</small>
        <button className="btn ink" disabled={text === saved} onClick={() => api.saveUserProfile(text).then(() => (setSaved(text), toast("已保存，下一句话起生效"))).catch(fail)}>保存</button>
      </div>
    </section>
  );
}

type Schedules = Awaited<ReturnType<typeof api.schedules>>;
const NO_ROLES: DataOverview["roles"] = [];

/** 角色头像：有 avatar.png 用图，没有用名字的第一个字 */
const Avatar = ({ name, url, size = "" }: { name: string; url?: string; size?: "" | "xl" }) =>
  url ? <img className={`dp-av ${size}`} src={url} alt="" /> : <span className={`dp-av ${size}`}>{name.slice(0, 1)}</span>;

/** 折叠条和列表里统一用的箭头：收起 ›，展开 ⌄ */
const Chev = () => <i className="dp-chev" aria-hidden="true" />;

/** 已整理的比例：一条细条加百分比 */
const Pct = ({ done, total }: { done: number; total: number }) => {
  const p = total ? Math.round((done / total) * 100) : 0;
  return <span className="dp-pct"><i style={{ "--p": `${p}%` } as CSSProperties} />{done ? `${p}%` : "—"}</span>;
};

/** 数据页。第一层是全局的汇总和每个角色一行；点一行进到这个角色的摘要、完整记录、日子、记忆和定时任务 */
function DataPane({ fail, current, replying, onReset, toast, active }: { fail: (e: unknown) => void; current?: string; replying?: string; onReset: () => void; toast: (text: string) => void; active: boolean }) {
  const [data, setData] = useState<DataOverview>();
  const [jobs, setJobs] = useState<Schedules>([]);
  const [drill, setDrill] = useState<string>();
  // 还没读到时给同一个空数组：每次给新的，头像就会一直重读
  const avatars = useAvatars(data?.roles ?? NO_ROLES, data);
  const load = useCallback(() => {
    api.dataOverview().then(setData).catch(fail);
    api.schedules().then(setJobs).catch(fail);
  }, [fail]);
  useEffect(() => {
    if (!active) return;
    let live = true;
    api.dataOverview().then((d) => live && setData(d)).catch((e) => live && fail(e));
    api.schedules().then((j) => live && setJobs(j)).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [active, fail]);
  const role = data?.roles.find((r) => r.slug === drill);
  if (role) {
    return <RoleDetail role={role} avatar={avatars[role.slug]} current={current} replying={replying} jobs={jobs} setJobs={setJobs} back={() => (setDrill(undefined), load())} onChanged={load} onReset={onReset} fail={fail} toast={toast} />;
  }
  const total = data?.parts.reduce((n, p) => n + p[1], 0) ?? 0;
  const images = data?.parts.find((p) => p[0] === "图片")?.[2] ?? 0;
  const num = (n: number) => <span className={n ? "dp-num" : "dp-num zero"}>{n}</span>;
  return (
    <section className="pane">
      <header><h2 className="h">DATA</h2><p>对话、角色和配置都在本机。模型配在别处时，发给它的内容除外。</p></header>
      {data && (
        <>
          <ul className="stats">
            {([["消息", data.messages], ["角色", data.roles.length], ["技能", data.skills.length], ["图片", images], ["记忆", data.roles.reduce((n, r) => n + r.memories, 0)]] as const).map(([label, n]) => (
              <li key={label}><b>{n}</b><span>{label}</span></li>
            ))}
          </ul>

          <Row title="占用空间" note={<span style={{ fontFamily: "var(--mono)" }}>{data.dir} · 共 {size(total)}</span>}>
            <button className="btn" onClick={() => api.openDataDir().catch(fail)}>在访达中显示</button>
          </Row>
          <div className="usage" role="img" aria-label={data.parts.map(([name, bytes]) => `${name} ${size(bytes)}`).join("，")}>
            {data.parts.map(([name, bytes], i) => bytes > 0 && <i key={name} style={{ flexGrow: bytes, background: PART_COLORS[i % PART_COLORS.length] }} />)}
          </div>
          <ul className="usage-key">
            {data.parts.map(([name, bytes], i) => (
              <li key={name}><i style={{ background: PART_COLORS[i % PART_COLORS.length] }} />{name}<span>{size(bytes)}</span></li>
            ))}
          </ul>

          <Row title="技能" note={<>写给她的做事说明，格式和 Claude 的 skill 一样，所有角色共用。她觉得用得上时会自己打开；对话里以 <span style={{ fontFamily: "var(--mono)" }}>/名字</span> 开头是指定用它</>}>
            <button className="btn" onClick={() => api.openDataDir("skills").catch(fail)}>打开文件夹</button>
          </Row>
          {data.skills.length === 0 ? <p className="data-empty">还没有技能</p> : (
            <ul className="data-list">
              {data.skills.map((k) => <li key={k.name}><div><b>/{k.name}</b><span>{k.description}</span></div></li>)}
            </ul>
          )}

          <div className="dp-sec"><h3>角色</h3><small>点进去看她的对话摘要、完整记录、日子、记忆和定时任务</small></div>
          <div className="dp-card dp-rows">
            <div className="dp-th"><span>角色</span><span>消息</span><span>记忆</span><span>定时</span><span>已整理</span><span /></div>
            <ul>
              {data.roles.map((r) => (
                <li key={r.slug}>
                  <button onClick={() => setDrill(r.slug)}>
                    <span className="dp-nm"><Avatar name={r.name} url={avatars[r.slug]} /><div><b>{r.name}</b><small>{r.mood || "还没有心情记录"}</small></div></span>
                    {num(r.messages)}{num(r.memories)}{num(jobs.filter((j) => j.role === r.slug).length)}
                    <Pct done={r.summarized} total={r.messages} />
                    <Chev />
                  </button>
                </li>
              ))}
            </ul>
          </div>
        </>
      )}
    </section>
  );
}

/** 数据页里一个角色的详情：每类数据一个折叠条，收起时一行写着概况 */
function RoleDetail({ role, avatar, current, replying, jobs, setJobs, back, onChanged, onReset, fail, toast }: {
  role: DataOverview["roles"][number]; avatar?: string; current?: string; replying?: string; jobs: Schedules; setJobs: (f: (l: Schedules) => Schedules) => void;
  back: () => void; onChanged: () => void; onReset: () => void; fail: (e: unknown) => void; toast: (text: string) => void;
}) {
  const [rd, setRd] = useState<RoleData>();
  const [open, setOpen] = useState<Record<string, boolean>>({ summary: true });
  const reload = useCallback(() => api.roleData(role.slug).then(setRd).catch(fail), [role.slug, fail]);
  useEffect(() => {
    let live = true;
    api.roleData(role.slug).then((d) => live && setRd(d)).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [role.slug, fail]);
  const [armed, arm] = useArmed();
  const who = role.name;
  const isCurrent = role.slug === current;
  const isReplying = role.slug === replying;
  const mine = jobs.filter((j) => j.role === role.slug);
  async function reset(memory: boolean) {
    try {
      const n = await api.resetRole(role.slug, memory);
      if (isCurrent) onReset();
      await reload();
      onChanged();
      toast(memory ? `和${who}的对话和记忆都清空了` : `清空了 ${n} 条消息`);
    } catch (e) {
      fail(e);
    }
  }
  const fold = (key: string, title: string, hint: string, body: ReactNode) => (
    <div className="dp-card dp-fold" key={key}>
      <button aria-expanded={!!open[key]} onClick={() => setOpen((o) => ({ ...o, [key]: !o[key] }))}><Chev /><h4>{title}</h4><small>{hint}</small></button>
      {open[key] && <div>{body}</div>}
    </div>
  );
  const s = rd?.state;
  // 完整记录按天分组，新的在前（后端给的已经是新的在前）
  const days = (rd?.chronicle ?? []).reduce<[string, ChronicleEntry[]][]>((out, e) => {
    const day = e.from.slice(0, 10) || e.id.slice(0, 10);
    const last = out[out.length - 1];
    if (last && last[0] === day) last[1].push(e);
    else out.push([day, [e]]);
    return out;
  }, []);
  return (
    <section className="pane">
      <div className="dp-crumb"><button className="btn" onClick={back}>← 数据</button><span className="mono">DATA / <b>{who}</b></span></div>
      <div className="dp-head"><Avatar name={who} url={avatar} size="xl" /><div><h3>{who}</h3><span className="mono">{role.messages} 条消息</span></div></div>
      {rd && s && (
        <>
          {fold("summary", "对话摘要", rd.summary ? `已整理 ${rd.summarized} 条 · ${rd.summary}` : "还没有", rd.summary ? (
            <>
              <blockquote className="dp-quote">{rd.summary}</blockquote>
              <div className="dp-cover"><span>已整理 {rd.summarized} / {role.messages} 条</span><Pct done={rd.summarized} total={role.messages} /></div>
              <p className="data-empty">每轮带给她的「现在进行到哪了」：后台每整理一段，就按最近的对话重新梳理一遍。更早的细节在完整记录里</p>
            </>
          ) : <p className="data-empty">还没有。聊过一段、你停下来之后，后台会整理</p>)}

          {fold("chronicle", "完整记录", rd.chronicle.length ? `${rd.chronicle.length} 段 · 最近：${rd.chronicle[0].title}` : "还没有", (
            <>
              {days.length === 0 ? <p className="data-empty">还没有。聊过一段、你停下来之后，后台会把这一段记下来</p> : days.map(([day, entries]) => (
                <div className="dp-day" key={day}>
                  <span className="mono">{day}</span>
                  <ul className="data-list">
                    {entries.map((e) => <ChronicleItem key={e.id} role={role.slug} e={e} onChanged={reload} fail={fail} toast={toast} />)}
                  </ul>
                </div>
              ))}
              <p className="data-empty">一段只写一次，之后的整理不会改写它。清空对话时留着，全部重置才删。{who}自己也能查、改、删</p>
            </>
          ))}

          {fold("day", "她的日子", [rd.day?.[0], s.mood].filter(Boolean).join(" · ") || "还没写过", (
            <>
              {rd.day && (
                <ul className="dp-tl">
                  {rd.day[1].split("\n").filter((l) => l.trim()).map((line, i) => {
                    const k = line.indexOf("：");
                    const [t, x] = k > 0 && k < 6 ? [line.slice(0, k), line.slice(k + 1)] : ["", line];
                    return <li key={i} className={t === "惦记着" ? "mind" : ""}><span>{t}</span><i /><p>{x}</p></li>;
                  })}
                </ul>
              )}
              {s.mood && <div className="dp-mood">{s.mood}</div>}
              {s.on_mind.length > 0 && <ul className="dp-minds">{s.on_mind.map((x) => <li key={x}>{x}</li>)}</ul>}
              {s.dates.length > 0 && <div className="dp-chips">{s.dates.map((d) => <span key={d.date + d.what}>{d.date} · {d.what}</span>)}</div>}
              {!rd.day && !s.mood && !s.on_mind.length && <p className="data-empty">还没有，聊过之后后台会写</p>}
            </>
          ))}

          {fold("memory", "长期记忆", rd.memories.length ? `${rd.memories.length} 个文件 · ${rd.memories.map((m) => m.name).join("、")}` : "还没有", (
            <>
              {rd.memories.length === 0 ? <p className="data-empty">{who}还没有记忆。聊到关于你的事时她会自己记下来</p> : (
                <ul className="data-list">
                  {rd.memories.map((m) => (
                    <li key={m.name}>
                      <details>
                        <summary><b>{m.name}</b><span>{m.description}</span></summary>
                        <pre>{m.content}</pre>
                      </details>
                    </li>
                  ))}
                </ul>
              )}
              <div className="dp-foot"><small>普通的 md 文件，可以直接改或者删</small><button className="btn chip" onClick={() => api.openDataDir("memory", role.slug).catch(fail)}>打开文件夹</button></div>
            </>
          ))}

          {fold("jobs", "定时任务", mine.length ? mine.map((j) => `${fmtAt(j.at)} ${j.text}`).join("；") : "没有", mine.length === 0 ? <p className="data-empty">现在没有排着的。可以跟{who}说“明早九点提醒我……”</p> : (
            <ul className="dp-jobs">
              {mine.map((j) => (
                <li key={j.id}>
                  <time>{fmtAt(j.at)}</time><span>{j.text}</span>{j.repeat && <em>{REPEATS[j.repeat] ?? j.repeat}</em>}
                  <button className="btn chip" onClick={() => api.cancelSchedule(j.id).then(() => setJobs((l) => l.filter((x) => x.id !== j.id))).catch(fail)}>取消</button>
                </li>
              ))}
            </ul>
          ))}
        </>
      )}
      <div className="dp-danger">
        <div><b>清空和{who}的对话</b><small>清空对话只删消息、摘要和任务清单，她还记得长期记忆和完整记录里的事；全部重置连记忆、完整记录、她的日子和心情一起删，像刚认识一样。删了找不回来</small></div>
        <button className={armed === "clear" ? "btn warn" : "btn"} disabled={isReplying} onClick={() => arm("clear", () => reset(false))}>{armed === "clear" ? "再点一次确认" : "清空对话"}</button>
        <button className={armed === "reset" ? "btn warn" : "btn"} disabled={isReplying} onClick={() => arm("reset", () => reset(true))}>{armed === "reset" ? "再点一次确认" : "全部重置"}</button>
      </div>
    </section>
  );
}

/** 完整记录里的一段：点开看全文，可以就地改、删 */
function ChronicleItem({ role, e, onChanged, fail, toast }: { role: string; e: ChronicleEntry; onChanged: () => void; fail: (e: unknown) => void; toast: (text: string) => void }) {
  const [edit, setEdit] = useState<{ title: string; content: string }>();
  const [armed, arm] = useArmed();
  // 同一天只写时刻
  const time = e.to.slice(0, 10) === e.from.slice(0, 10) ? `${e.from.slice(11)}–${e.to.slice(11)}` : `${e.from} – ${e.to}`;
  const save = () => edit && api.chronicleSave(role, e.id, edit.title, edit.content).then(() => (setEdit(undefined), onChanged(), toast("这一段改好了"))).catch(fail);
  const remove = () => api.chronicleDelete(role, e.id).then(() => (onChanged(), toast("这一段删掉了"))).catch(fail);
  return (
    <li>
      <details>
        <summary><b className="dp-ctitle">{e.title}</b><span>{time}</span></summary>
        {edit ? (
          <div className="dp-edit">
            <input className="me-text" value={edit.title} aria-label="标题" onChange={(ev) => setEdit({ ...edit, title: ev.target.value })} />
            <textarea className="me-text" rows={6} value={edit.content} aria-label="内容" onChange={(ev) => setEdit({ ...edit, content: ev.target.value })} />
            <div><button className="btn chip" onClick={() => setEdit(undefined)}>取消</button><button className="btn chip ink" disabled={!edit.content.trim()} onClick={save}>保存</button></div>
          </div>
        ) : (
          <>
            <pre>{e.content}</pre>
            <div className="dp-acts">
              <button className="btn chip" onClick={() => setEdit({ title: e.title, content: e.content })}>编辑</button>
              <button className={armed === "del" ? "btn chip warn" : "btn chip"} onClick={() => arm("del", remove)}>{armed === "del" ? "再点一次确认" : "删除"}</button>
            </div>
          </>
        )}
      </details>
    </li>
  );
}

const fmtAt = (at: number) => new Date(at * 1000).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });

/** 「一行一个」的文本和键值对之间互转。sep 是键和值之间的分隔符 */
const toLines = (o: Record<string, string> | undefined, sep: string) => Object.entries(o ?? {}).map(([k, v]) => `${k}${sep}${v}`).join("\n");
const fromLines = (text: string, sep: string) =>
  Object.fromEntries(text.split("\n").map((l) => l.split(sep)).filter((p) => p.length > 1 && p[0].trim()).map(([k, ...v]) => [k.trim(), v.join(sep).trim()]));

/** 正在编辑的一个服务。命令、请求头、环境变量在表单里是多行文本，保存时再拆开 */
interface McpDraft {
  name: string;
  kind: "url" | "command";
  url: string;
  command: string;
  headers: string;
  env: string;
}
const toDraft = (v?: McpServer): McpDraft => ({
  name: v?.name ?? "",
  kind: v?.command?.length ? "command" : "url",
  url: v?.url ?? "",
  command: (v?.command ?? []).join("\n"),
  headers: toLines(v?.headers, ": "),
  env: toLines(v?.env, "="),
});
/** base 是保存过的那份：界面上不改的字段（只接哪些工具、是否停用）原样带回去 */
const fromDraft = (d: McpDraft, base?: McpServer): McpServer => ({
  ...base,
  name: d.name.trim(),
  url: d.kind === "url" ? d.url.trim() : "",
  command: d.kind === "command" ? d.command.split("\n").map((l) => l.trim()).filter(Boolean) : [],
  headers: d.kind === "url" ? fromLines(d.headers, ":") : {},
  env: d.kind === "command" ? fromLines(d.env, "=") : {},
});

/** 外部工具服务（MCP）：加、改、删、开关、试连。 */
function McpPane({ cfg, save, fail, active }: { cfg: Config; save: (p: ConfigPatch) => Promise<boolean>; fail: (e: unknown) => void; active: boolean }) {
  const servers = cfg.mcp ?? [];
  const [status, setStatus] = useState<Awaited<ReturnType<typeof api.mcpStatus>>>([]);
  const [connecting, setConnecting] = useState(false);
  /** 正在编辑第几个；servers.length 表示正在加一个新的 */
  const [open, setOpen] = useState<number | null>(null);
  const [draft, setDraft] = useState<McpDraft>(toDraft());
  const [test, setTest] = useState<{ state: "idle" | "busy" | "ok" | "fail"; text: string }>({ state: "idle", text: "还没测过" });
  const [armed, arm] = useArmed();

  const refresh = useCallback((again: boolean) => {
    setConnecting(true);
    api.mcpStatus(again).then(setStatus).catch(fail).finally(() => setConnecting(false));
  }, [fail]);
  // 配置变了（保存、开关、删除）或重新打开设置就重新看一遍状态
  const serversKey = JSON.stringify(servers);
  useEffect(() => {
    if (!active) return;
    let live = true;
    setConnecting(true);
    api.mcpStatus(false).then((s) => live && setStatus(s)).catch((e) => live && fail(e)).finally(() => live && setConnecting(false));
    return () => {
      live = false;
    };
  }, [active, serversKey, fail]);

  const edit = (i: number | null) => {
    setOpen(i);
    setDraft(toDraft(i === null ? undefined : servers[i]));
    setTest({ state: "idle", text: "还没测过" });
  };
  const set = (patch: Partial<McpDraft>) => setDraft({ ...draft, ...patch });
  const commit = () => {
    const next = [...servers];
    next[open!] = fromDraft(draft, servers[open!]);
    // 没存成（比如名字不合规）就留着表单，填的东西不丢
    return save({ mcp: next }).then((ok) => ok && setOpen(null));
  };
  async function runTest() {
    setTest({ state: "busy", text: "连接中…" });
    try {
      const tools = await api.testMcp(fromDraft(draft));
      setTest({ state: "ok", text: `连上了，${tools.length} 个工具：${tools.slice(0, 6).join("、")}${tools.length > 6 ? " 等" : ""}` });
    } catch (e) {
      setTest({ state: "fail", text: String(e) });
    }
  }

  const form = (
    <div className="stack model-edit">
      <div className="two">
        <div className="field">
          <label htmlFor="x-name">名字</label>
          <div className="in"><input id="x-name" value={draft.name} placeholder="小写字母、数字、连字符，比如 notion" onChange={(e) => set({ name: e.target.value })} spellCheck={false} /></div>
        </div>
        <div className="field">
          <label>连接方式</label>
          <div className="seg">
            <button type="button" aria-pressed={draft.kind === "url"} onClick={() => set({ kind: "url" })}>网址</button>
            <button type="button" aria-pressed={draft.kind === "command"} onClick={() => set({ kind: "command" })}>本机命令</button>
          </div>
        </div>
      </div>
      {draft.kind === "url" ? (
        <>
          <div className="field">
            <label htmlFor="x-url">网址</label>
            <div className="in"><input id="x-url" value={draft.url} placeholder="https://…/mcp" onChange={(e) => set({ url: e.target.value })} spellCheck={false} /></div>
          </div>
          <div className="field">
            <label htmlFor="x-headers">请求头（放密钥用，可以不填）</label>
            <textarea id="x-headers" className="lines" rows={2} value={draft.headers} placeholder={"一行一个，比如\nAuthorization: Bearer xxx"} onChange={(e) => set({ headers: e.target.value })} spellCheck={false} />
          </div>
        </>
      ) : (
        <>
          <div className="field">
            <label htmlFor="x-command">命令和参数</label>
            <textarea id="x-command" className="lines" rows={4} value={draft.command} placeholder={"一行一个，第一行是程序。比如\nnpx\n-y\n@modelcontextprotocol/server-filesystem\n/Users/你/Documents"} onChange={(e) => set({ command: e.target.value })} spellCheck={false} />
          </div>
          <div className="field">
            <label htmlFor="x-env">环境变量（可以不填）</label>
            <textarea id="x-env" className="lines" rows={2} value={draft.env} placeholder={"一行一个，比如\nAPI_KEY=xxx"} onChange={(e) => set({ env: e.target.value })} spellCheck={false} />
          </div>
        </>
      )}
      <div className="model-acts">
        <span className="test-out">
          {test.state !== "idle" && <i className={test.state === "busy" ? "led on" : "led"} style={test.state === "ok" ? { background: "var(--ink)" } : undefined} />}{" "}
          {test.text}
        </span>
        <button className="btn" disabled={test.state === "busy"} onClick={runTest}>测试连接</button>
        <button className="btn pri" disabled={!draft.name.trim()} onClick={commit}>保存</button>
      </div>
    </div>
  );

  return (
    <section className="pane">
      <header>
        <h2 className="h">TOOLS+</h2>
        <p>接入外部的工具服务（MCP）。接上之后，那个服务的工具她就能用。服务没有声明只读的工具，第一次用会先问你。</p>
      </header>
      <ul className="roles">
        {servers.map((v, i) => {
          const st = status.find((x) => x.name === v.name);
          const state = v.disabled ? "已停用" : connecting && !st ? "连接中…" : st?.error ? `连不上：${st.error}` : st ? `${st.tools.length} 个工具` : "";
          return (
            <li key={v.name} className="model">
              <div className="model-row">
                <span className="av">{v.name.slice(0, 1).toUpperCase()}</span>
                <div>
                  <b>{v.name}</b>
                  <small style={st?.error && !v.disabled ? { color: "var(--red)" } : undefined} title={st?.tools.join("、")}>
                    {v.command?.length ? v.command.join(" ") : v.url} · {state}
                  </small>
                </div>
                <Switch on={!v.disabled} label={`启用 ${v.name}`} onChange={(on) => save({ mcp: servers.map((x, k) => (k === i ? { ...x, disabled: !on } : x)) })} />
                <button className="btn" onClick={() => edit(open === i ? null : i)}>{open === i ? "收起" : "编辑"}</button>
                <button className={armed === `x${i}` ? "btn warn" : "btn"} onClick={() => arm(`x${i}`, () => save({ mcp: servers.filter((_, k) => k !== i) }).then((ok) => ok && setOpen(null)))}>
                  {armed === `x${i}` ? "确认删除" : "删除"}
                </button>
              </div>
              {open === i && form}
            </li>
          );
        })}
        {open === servers.length && (
          <li className="model">
            <div className="model-row"><span className="av">+</span><div><b>{draft.name || "新服务"}</b><small>还没保存</small></div><button className="btn" onClick={() => edit(null)}>取消</button></div>
            {form}
          </li>
        )}
      </ul>
      {servers.length === 0 && open === null && <p className="data-empty">还没有接入任何服务。</p>}
      {open !== servers.length && (
        <Row title="添加服务" note="填一个网址，或者一条在本机启动的命令">
          <button className="btn" disabled={connecting || !servers.length} onClick={() => refresh(true)}>{connecting ? "连接中…" : "全部重新连接"}</button>
          <button className="btn ink" onClick={() => edit(servers.length)}>添加</button>
        </Row>
      )}
    </section>
  );
}
