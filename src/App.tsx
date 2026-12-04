import { CSSProperties, FormEvent, Fragment, useEffect, useRef, useState } from "react";
import { api, Card, Decision, Message, Role, ToolRecord } from "./api";
import Settings, { Prefs } from "./Settings";

type Mood = "idle" | "listen" | "think" | "talk" | "poke" | "pleased";
const MOODS: Record<Mood, string> = { idle: "平静", listen: "在听", think: "在想", talk: "说话中", poke: "不耐烦", pleased: "还行" };
// ponytail: 戳一下的反应是固定的几句中性的话；要贴合角色时从角色目录里读
const POKES = ["……", "嗯？", "在。", "？"];

const TOOL_NAMES: Record<string, string> = {
  skill: "看技能", memory_read: "翻记忆", memory_write: "记下来", list_dir: "列目录", read_file: "读文件", write_file: "写文件", open: "打开", run_shell: "执行命令", fetch_url: "抓网页", generate_image: "画图",
};
const toolName = (name: string) => TOOL_NAMES[name] ?? name;
const STATUS = { ok: "完成", error: "出错", cancelled: "已取消" };

const day = (unix: number) =>
  new Date(unix * 1000).toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric" });

function loadPrefs(): Prefs {
  const defaults: Prefs = { portrait: true, gaze: true, poke: true, accent: "#E3241B" };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem("yori-prefs") ?? "{}") };
  } catch {
    return defaults;
  }
}

export default function App() {
  const [roles, setRoles] = useState<Role[]>([]);
  const [slug, setSlug] = useState<string>();
  const [messages, setMessages] = useState<Message[]>([]);
  const [draft, setDraft] = useState("");
  const [skills, setSkills] = useState<{ name: string; description: string }[]>([]);
  /** 正在生成的回复；null 表示空闲 */
  const [streaming, setStreaming] = useState<string | null>(null);
  const [error, setError] = useState<string>();
  /** 正在执行的工具；生成中刚画出来的图 */
  const [activity, setActivity] = useState<string>();
  const [liveImages, setLiveImages] = useState<string[]>([]);
  /** 这一轮里出现过的确认卡片；decision 有值表示已经回应 */
  /** 这次运行里判出越线的回复，以及越的是哪几条 */
  const [flags, setFlags] = useState<Record<number, string[]>>({});
  const busyRef = useRef(false);
  const [confirms, setConfirms] = useState<{ id: number; card: Card; decision?: Decision }[]>([]);
  const [mood, setMoodState] = useState<Mood>("idle");
  const [bubble, setBubble] = useState({ text: "", on: false });
  const [toast, setToast] = useState({ text: "", on: false });
  const [prefs, setPrefsState] = useState(loadPrefs);
  const [settings, setSettings] = useState(false);
  const [budget, setBudget] = useState(24000);
  /** 可用的模型名，和这次运行里选的主模型（不存盘，重开应用回到默认的） */
  const [models, setModels] = useState<string[]>([]);
  const [model, setModel] = useState<string>();
  const lastDefault = useRef<string>();

  const stage = useRef<HTMLDivElement>(null);
  const portrait = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const log = useRef<HTMLDivElement>(null);
  const moodRef = useRef<Mood>("idle");
  const timers = useRef<Record<string, number>>({});
  const pokes = useRef(0);
  const busy = streaming !== null;
  busyRef.current = busy;
  const current = roles.find((r) => r.slug === slug);

  /** 同名的定时器只留最后一个 */
  const later = (name: string, ms: number, fn: () => void) => {
    clearTimeout(timers.current[name]);
    timers.current[name] = window.setTimeout(fn, ms);
  };
  const flash = (text: string) => {
    setToast({ text, on: true });
    later("toast", 1800, () => setToast((t) => ({ ...t, on: false })));
  };

  // ---- 视线：-1..1 的方向直接写进 CSS 变量，不经过 React，鼠标移动时不重绘整棵树
  const look = (x: number, y: number) => {
    stage.current?.style.setProperty("--lx", x.toFixed(3));
    stage.current?.style.setProperty("--ly", y.toFixed(3));
  };
  const lookAt = (px: number, py: number) => {
    const r = portrait.current?.getBoundingClientRect();
    if (!r?.width) return;
    const dx = px - (r.left + r.width / 2), dy = py - (r.top + r.height * 0.4);
    const d = Math.hypot(dx, dy) || 1, k = Math.min(1, d / 280);
    look((dx / d) * k, (dy / d) * k);
  };

  function setMood(m: Mood, backAfter?: number) {
    clearTimeout(timers.current.mood);
    moodRef.current = m;
    setMoodState(m);
    if (m === "think") look(-0.6, -0.8);
    if (m === "talk") look(0, 0.1);
    if (m === "listen" && input.current) {
      const r = input.current.getBoundingClientRect();
      lookAt(r.left + r.width / 2, r.top + r.height / 2);
    }
    if (backAfter) later("mood", backAfter, () => setMood("idle"));
  }

  function setPrefs(p: Prefs) {
    setPrefsState(p);
    try {
      localStorage.setItem("yori-prefs", JSON.stringify(p));
    } catch {
      // 存不了就只在这次运行里生效
    }
  }
  useEffect(() => {
    document.documentElement.style.setProperty("--red", prefs.accent);
  }, [prefs.accent]);

  async function reloadRoles() {
    const list = await api.listRoles();
    setRoles(list);
    // 当前角色被删掉了，就换到第一个
    setSlug((s) => (list.some((r) => r.slug === s) ? s : list[0]?.slug));
  }
  useEffect(() => {
    reloadRoles().catch((e) => setError(String(e)));
  }, []);
  useEffect(() => {
    if (slug) api.history(slug).then(setMessages).catch((e) => setError(String(e)));
  }, [slug]);
  // 设置关掉后预算可能变了，CONTEXT 的读数要跟上
  useEffect(() => {
    if (settings) return;
    api
      .getConfig()
      .then((c) => {
        const names = c.models.map((m) => m.name);
        setBudget(c.history_budget);
        setModels(names);
        // 默认的主模型在设置里被改了，就跟过去；否则选着的模型还在就不动
        const changed = lastDefault.current !== c.default_model;
        lastDefault.current = c.default_model;
        setModel((m) => (!changed && m && names.includes(m) ? m : c.default_model));
      })
      .catch(() => {});
  }, [settings]);
  useEffect(() => {
    log.current?.scrollTo(0, log.current.scrollHeight);
  }, [messages, streaming, error, activity, liveImages, confirms]);

  // 回复之后的检查：越线的那条变灰并注明原因；情绪反映到立绘上
  useEffect(() => {
    const off = api.onJudged((j) => {
      if (j.violated.length) {
        setFlags((f) => ({ ...f, [j.id]: j.violated }));
        setMessages((all) => all.map((m) => (m.id === j.id ? { ...m, in_context: false } : m)));
      }
      // 用户已经在说下一句、她已经在想了，就不打断
      if (!busyRef.current && j.mood !== "calm") setMood(j.mood === "pleased" ? "pleased" : "poke", 2600);
    });
    return () => void off.then((f) => f());
  }, []);

  // 生成中不切换角色，否则回复会显示到别的角色下面
  function nextRole() {
    if (busy || roles.length < 2) return;
    const i = roles.findIndex((r) => r.slug === slug);
    setSlug(roles[(i + 1) % roles.length].slug);
  }

  // 每次渲染后重新绑定，回调里用到的都是最新的状态
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (e.key === "Escape" && settings) setSettings(false);
      else if (mod && e.key === ",") setSettings(!settings);
      else if (mod && e.key === "\\") setPrefs({ ...prefs, portrait: !prefs.portrait });
      else if (mod && e.key === "k") nextRole();
      else return;
      e.preventDefault();
    };
    const onMove = (e: PointerEvent) => {
      const m = moodRef.current;
      if (prefs.gaze && (m === "idle" || m === "pleased" || m === "poke")) lookAt(e.clientX, e.clientY);
    };
    const onLeave = () => look(0, 0);
    window.addEventListener("keydown", onKey);
    window.addEventListener("pointermove", onMove);
    document.addEventListener("pointerleave", onLeave);
    return () => {
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerleave", onLeave);
    };
  });

  function poke() {
    if (busy || !prefs.poke) return;
    const n = ++pokes.current;
    setBubble({ text: POKES[(n - 1) % POKES.length], on: true });
    later("bubble", 2400, () => setBubble((b) => ({ ...b, on: false })));
    setMood(n % POKES.length === 0 ? "pleased" : "poke", 1900);
    // 重新触发动画
    portrait.current?.classList.remove("hit");
    void portrait.current?.offsetWidth;
    portrait.current?.classList.add("hit");
  }

  // 输入以 / 开头、还没打空格时，列出名字对得上的技能
  const skillHints = /^\/[a-z0-9-]*$/.test(draft) ? skills.filter((s) => s.name.startsWith(draft.slice(1))) : [];

  async function send(e: FormEvent) {
    e.preventDefault();
    const text = draft.trim();
    if (!text || !slug || busy) return;
    setDraft("");
    setError(undefined);
    setStreaming("");
    setMood("think");
    setMessages((m) => [
      ...m,
      { id: -Date.now(), sender: "user", content: text, in_context: true, created_at: Date.now() / 1000, tools: [] },
    ]);
    let talking = false;
    try {
      await api.send(slug, text, model, (ev) => {
        if (ev.type === "delta") {
          if (!talking) setMood("talk");
          talking = true;
          setStreaming((s) => (s ?? "") + ev.text);
        } else if (ev.type === "tool") {
          // 办事的时候她在想，不在说
          setActivity(ev.status === "start" ? ev.name : undefined);
          if (ev.status === "start") setMood("think");
        } else if (ev.type === "image") setLiveImages((l) => [...l, ev.b64]);
        else if (ev.type === "confirm") setConfirms((l) => [...l, { id: ev.id, card: ev.card }]);
        else setMessages((m) => [...m, ev.message]);
      });
      // 一个字都没收到就被停止时，直接回到平静
      if (talking) setMood("pleased", 1400);
      else setMood("idle");
    } catch (e) {
      setError(String(e));
      setMood("idle");
    } finally {
      setStreaming(null);
      setActivity(undefined);
      setLiveImages([]);
      setConfirms([]);
    }
  }

  function decide(id: number, decision: Decision) {
    setConfirms((l) => l.map((c) => (c.id === id ? { ...c, decision } : c)));
    api.resolveConfirm(id, decision).catch((e) => flash(String(e)));
  }

  /** 「不像她」：这条回复保留，但不再发给模型；再点一次撤销 */
  async function toggleContext(m: Message) {
    try {
      await api.setInContext(m.id, !m.in_context);
      setMessages((all) => all.map((x) => (x.id === m.id ? { ...x, in_context: !m.in_context } : x)));
      // 手动改过，就不再显示自动判定的原因
      setFlags(({ [m.id]: _, ...rest }) => rest);
      if (m.in_context) setMood("poke", 1900);
    } catch (e) {
      flash(String(e));
    }
  }

  const used = messages.filter((m) => m.in_context).reduce((n, m) => n + m.content.length, 0);
  const lastReply = [...messages].reverse().find((m) => m.sender === "assistant")?.id;
  const title = (slug ?? "").toUpperCase();

  return (
    <>
      <div id="stage" ref={stage} data-portrait={prefs.portrait ? "on" : "off"} data-mood={mood}>
        <aside className="device" aria-label="角色">
          <div className="device-in">
            <div className="tag"><span>YORISHIRO / 依り代</span><span className="live"><i />LIVE</span></div>

            <div className="slab">
              <button id="portrait" ref={portrait} aria-label={`戳一下${current?.name ?? ""}`} onClick={poke}>
                <Face />
              </button>
              <div id="bubble" role="status" className={bubble.on ? "on" : ""}>{bubble.text}</div>
            </div>

            {/* 点阵字体只有拉丁字母，大字用目录名；名字太长就缩小 */}
            <h2 className="name" style={{ fontSize: Math.min(92, 560 / Math.max(1, title.length)) }}>
              {title}
              <small>{[current?.name, current?.description].filter(Boolean).join(" · ")}</small>
            </h2>

            <ul className="specs">
              <li><span>MOOD</span><i /><span id="mood">{MOODS[mood]}</span></li>
              <li><span>MESSAGES</span><i /><span>{messages.length} 条</span></li>
              <li><span>CONTEXT</span><i /><span>{Math.min(100, Math.round((used / budget) * 100))} %</span></li>
            </ul>
          </div>
        </aside>

        <main className="chat">
          <div className="bar">
            <h1>
              <button onClick={nextRole} title={roles.length > 1 ? "切换角色（⌘K）" : undefined}>{title}</button>
            </h1>
            <span className="sub"><i />主线对话</span>
            {models.length > 0 && (
              <select className="model-pick" aria-label="主模型" title="这次对话用的主模型" value={model ?? ""} disabled={busy} onChange={(e) => setModel(e.target.value)}>
                {models.map((m) => <option key={m}>{m}</option>)}
              </select>
            )}
            <span className="mini" aria-hidden="true">
              <svg viewBox="0 0 34 18">
                <g className="mm mm-idle" fill="#F6F6F2"><rect x="5" y="4" width="8" height="8" rx="1.5" /><rect x="21" y="4" width="8" height="8" rx="1.5" /></g>
                <g className="mm mm-think" fill="#F6F6F2"><rect x="5" y="3" width="8" height="4" rx="1.5" /><rect x="21" y="3" width="8" height="4" rx="1.5" /></g>
                <g className="mm mm-talk" fill="#F6F6F2"><rect x="5" y="4" width="8" height="8" rx="1.5" /><rect x="21" y="4" width="8" height="8" rx="1.5" /><rect x="14" y="14" width="6" height="3" rx="1.5" /></g>
                <g className="mm mm-poke" fill="var(--red)"><rect x="5" y="7" width="8" height="3" rx="1.5" /><rect x="21" y="7" width="8" height="3" rx="1.5" /></g>
              </svg>
            </span>
            <button className="toggle" aria-pressed={prefs.portrait} onClick={() => setPrefs({ ...prefs, portrait: !prefs.portrait })}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z" /><circle cx="12" cy="12" r="3" /><path className="slash" d="M4 4l16 16" />
              </svg>
              <span>{prefs.portrait ? "隐藏立绘" : "显示立绘"}</span>
            </button>
            <button className="gear" aria-label="设置" onClick={() => setSettings(true)}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
                <path d="M4 7h9M17 7h3M4 17h3M11 17h9" /><circle cx="15" cy="7" r="2.2" /><circle cx="9" cy="17" r="2.2" />
              </svg>
            </button>
          </div>

          <div id="log" ref={log} aria-live="polite">
            {messages.map((m, i) => (
              <Fragment key={m.id}>
                {(i === 0 || day(messages[i - 1].created_at) !== day(m.created_at)) && (
                  <div className="day">{day(m.created_at)}</div>
                )}
                {m.sender === "user" ? (
                  <div className="msg me">{m.content}</div>
                ) : (
                  <div className={m.id === lastReply ? "turn last" : "turn"}>
                    <div className={m.in_context ? "msg her" : "msg her out"}>{m.content}</div>
                    <Tools tools={m.tools} />
                    <button className="unlike" disabled={busy} onClick={() => toggleContext(m)}>
                      {m.in_context
                        ? `这句不像${current?.name ?? "她"}`
                        : flags[m.id]
                          ? `越过了底线：${flags[m.id].join("；")} · 不再发给模型 · 撤销`
                          : "已标记，不再发给模型 · 撤销"}
                    </button>
                  </div>
                )}
              </Fragment>
            ))}
            {streaming && <div className="msg her">{streaming}</div>}
            {liveImages.map((b64, i) => <img key={i} className="msg-img" src={`data:image/png;base64,${b64}`} alt="生成的图片" />)}
            {confirms.map(({ id, card, decision }) => (
              <section className="card" key={id} aria-label={`系统：${card.title}前确认`}>
                <header><span>SYSTEM</span><span>{card.risk === "external" ? "每次都要确认" : "执行前确认"}</span></header>
                <strong>{card.title}</strong>
                {card.lines.map(([label, value]) => <p key={label}><b>{label}</b>{value}</p>)}
                <div className="acts">
                  <button disabled={!!decision} onClick={() => decide(id, "deny")}>{decision === "deny" ? "已取消" : "取消"}</button>
                  {card.can_always && (
                    <button disabled={!!decision} onClick={() => decide(id, "always")}>{decision === "always" ? "已确认，以后不再问" : "以后不再问"}</button>
                  )}
                  <button data-confirm="" disabled={!!decision} onClick={() => decide(id, "approve")}>{decision === "approve" ? "已确认" : "确认"}</button>
                </div>
              </section>
            ))}
            {activity && !confirms.some((c) => !c.decision) && <div className="tool-live"><i />正在{toolName(activity)}…</div>}
            {error && <div className="err-line">{error}</div>}
          </div>

          {skillHints.length > 0 && (
            <ul className="skill-hints" aria-label="技能">
              {skillHints.map((s) => (
                <li key={s.name}>
                  <button type="button" onClick={() => { setDraft(`/${s.name} `); input.current?.focus(); }}>
                    <b>/{s.name}</b><span>{s.description}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
          <form id="composer" onSubmit={send}>
            <label htmlFor="input">TO {title}</label>
            <input
              id="input"
              ref={input}
              autoFocus
              autoComplete="off"
              value={draft}
              placeholder={current ? `对${current.name}说点什么` : ""}
              onKeyDown={(e) => {
                // Tab 补全成第一个匹配的技能
                if (e.key === "Tab" && skillHints.length) {
                  e.preventDefault();
                  setDraft(`/${skillHints[0].name} `);
                }
              }}
              onChange={(e) => {
                setDraft(e.target.value);
                // 刚打出 / 时取一次技能列表：技能是磁盘上的文件，随时可能增减
                if (e.target.value === "/") api.listSkills().then(setSkills).catch(() => {});
                if (busy) return;
                setMood("listen");
                later("typing", 1300, () => moodRef.current === "listen" && setMood("idle"));
              }}
            />
            {busy ? (
              <button type="button" className="stop" aria-label="停止生成" onClick={() => api.cancel()}>
                <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true"><rect width="14" height="14" rx="3" fill="currentColor" /></svg>
              </button>
            ) : (
              <button aria-label="发送">
                <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M12 19V5M6 11l6-6 6 6" /></svg>
              </button>
            )}
          </form>
        </main>
      </div>

      <Settings
        open={settings}
        onClose={() => setSettings(false)}
        prefs={prefs}
        setPrefs={setPrefs}
        roles={roles}
        slug={slug}
        busy={busy}
        onSwitch={setSlug}
        reloadRoles={reloadRoles}
        toast={flash}
      />
      <div id="toast" role="status" className={toast.on ? "on" : ""}><i />{toast.text}</div>
    </>
  );
}

/** 一条回复下面：生成的图片，和默认收起的工具调用记录。 */
function Tools({ tools }: { tools: ToolRecord[] }) {
  if (!tools.length) return null;
  return (
    <>
      {tools.map((t, i) => t.image && <ToolImage key={i} path={t.image} />)}
      <details className="tools">
        <summary>调用了 {tools.length} 次工具</summary>
        <ul>
          {tools.map((t, i) => (
            <li key={i} className={t.status}>
              <b>{toolName(t.name)}</b> {STATUS[t.status]}
              <code>{t.args}</code>
              {t.status === "error" && <span>{t.result}</span>}
            </li>
          ))}
        </ul>
      </details>
    </>
  );
}

function ToolImage({ path }: { path: string }) {
  const [url, setUrl] = useState<string>();
  useEffect(() => {
    let made: string | undefined;
    api.toolImage(path).then((bytes) => setUrl((made = URL.createObjectURL(new Blob([bytes], { type: "image/png" })))), () => {});
    return () => void (made && URL.revokeObjectURL(made));
  }, [path]);
  // 图片被删了或挪走了就不显示，调用记录里还看得到路径
  return url ? <img className="msg-img" src={url} alt="生成的图片" title={path} /> : null;
}

/** 点阵脸。显示哪组眼睛和嘴由 #stage 上的 data-mood 通过 CSS 决定。 */
function Face() {
  const dots = (pts: number[][]) => pts.map(([x, y]) => <circle key={`${x},${y}`} cx={x} cy={y} r="3.2" />);
  const bars = [61.8, 71.8, 81.8, 91.8, 101.8];
  return (
    <svg viewBox="0 0 170 170" aria-hidden="true" style={{ "--lit": "#F6F6F2" } as CSSProperties}>
      <defs>
        <pattern id="grid" width="10" height="10" patternUnits="userSpaceOnUse"><circle cx="5" cy="5" r="1.5" fill="#2B2B2B" /></pattern>
      </defs>
      <rect width="170" height="170" fill="url(#grid)" />
      <g className="gaze">
        <g className="eyes">
          <g className="x x-idle lit">
            <rect x="41.8" y="51.8" width="26.4" height="26.4" rx="3.2" /><rect x="101.8" y="51.8" width="26.4" height="26.4" rx="3.2" />
            <circle className="hot" cx="55" cy="65" r="3.2" /><circle className="hot" cx="115" cy="65" r="3.2" />
          </g>
          <g className="x x-think lit">{dots([[45, 65], [55, 65], [65, 65], [55, 55], [105, 65], [115, 65], [125, 65], [115, 55]])}</g>
          <g className="x x-poke hot">{dots([[45, 45], [55, 55], [45, 65], [55, 65], [65, 65], [125, 45], [115, 55], [105, 65], [115, 65], [125, 65]])}</g>
          <g className="x x-pleased lit">{dots([[45, 70], [55, 60], [65, 70], [105, 70], [115, 60], [125, 70]])}</g>
        </g>
      </g>
      <g className="m m-idle lit">{dots([[75, 115], [85, 115], [95, 115]])}</g>
      <g className="m m-listen lit">{dots([[85, 115]])}</g>
      <g className="m m-talk lit">{bars.map((x) => <rect key={x} x={x} y="100" width="6.4" height="30" rx="3.2" />)}</g>
      <g className="m m-think lit">{dots([[75, 115], [85, 115], [95, 115]])}</g>
      <g className="m m-poke hot">{dots([[65, 115], [75, 115], [85, 115], [95, 115], [105, 115]])}</g>
      <g className="m m-pleased lit">{dots([[65, 110], [75, 118], [85, 121], [95, 118], [105, 110]])}</g>
    </svg>
  );
}
