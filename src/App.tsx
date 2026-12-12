import { ClipboardEvent, CSSProperties, FormEvent, Fragment, ReactNode, useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, BackgroundJob, Card, CardEdit, ContextUsage, Decision, Message, Role, ToolRecord } from "./api";
import Settings, { Prefs } from "./Settings";
import { Reply } from "./Rich";
import Library, { useImage } from "./Library";
import { useAvatars } from "./avatars";
import { getCurrentWindow } from "@tauri-apps/api/window";

type Mood = "idle" | "listen" | "think" | "talk" | "poke" | "pleased";
const MOODS: Record<Mood, string> = { idle: "平静", listen: "在听", think: "在想", talk: "说话中", poke: "不耐烦", pleased: "还行" };
// ponytail: 戳一下的反应是固定的几句中性的话；要贴合角色时从角色目录里读
const POKES = ["……", "嗯？", "在。", "？"];

const TOOL_NAMES: Record<string, string> = {
  plan: "列计划", write_document: "存文档", schedule_add: "定时间", schedule_list: "看定时任务", schedule_cancel: "取消定时任务", calendar_events: "看日历", calendar_add: "加日程", todo_list: "看提醒事项", todo_add: "加提醒事项", feishu_chats: "看飞书会话", feishu_messages: "看飞书消息", feishu_search: "搜飞书消息", delegate: "派给帮手", skill: "看技能", memory_read: "翻记忆", memory_write: "记下来", list_dir: "列目录", read_file: "读文件", write_file: "写文件", open: "打开", run_shell: "执行命令", web_search: "搜索", fetch_url: "抓网页", generate_image: "画图",
};
// 外面接进来的工具叫 mcp_服务_工具，显示成「服务 · 工具」
const toolName = (name: string) => TOOL_NAMES[name] ?? name.replace(/^mcp_([^_]+)_(.+)$/, "用 $1 · $2");
/** 一句话最多带几张图，和后端的上限一致 */
const MAX_PASTED = 4;
/** 排着队、还没发出去的一句话。模型和思考开关按发出时的算 */
type Queued = { key: number; role: string; text: string; images: string[]; model?: string; think?: boolean };
const imageTag = (n: number) => `[图片 #${n}]`;
const jobLabel = (j: { kind: string }) => (j.kind === "image" ? "后台画图" : "帮手");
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
  // 多开的窗口在地址里带着要聊的角色；主窗口没有，用第一个
  // 新开的窗口由地址指定角色；否则回到上次退出前在聊的那个
  const [slug, setSlug] = useState(() => new URLSearchParams(location.search).get("role") ?? localStorage.getItem("yori.role") ?? undefined);
  useEffect(() => {
    if (slug) localStorage.setItem("yori.role", slug);
  }, [slug]);
  const [messages, setMessages] = useState<Message[]>([]);
  const [draft, setDraft] = useState("");
  /** 粘贴进来、等着随下一句发出去的图片（data URL） */
  const [pasted, setPasted] = useState<{ n: number; src: string }[]>([]);
  const pasteNo = useRef(0);
  /** 每个角色各留一份没发出去的草稿（连同粘贴的图）：换角色时存下这边的，取出那边的 */
  const drafts = useRef<Record<string, { draft: string; pasted: { n: number; src: string }[] }>>({});
  const shown = useRef(slug);
  useLayoutEffect(() => {
    const prev = shown.current;
    shown.current = slug;
    if (prev === slug) return;
    // 这里的 draft、pasted 还是换角色之前那一次渲染的，正好是上一个角色的
    if (prev) drafts.current[prev] = { draft, pasted };
    const next = (slug && drafts.current[slug]) || { draft: "", pasted: [] };
    setDraft(next.draft);
    setPasted(next.pasted);
    pasteNo.current = Math.max(0, ...next.pasted.map((p) => p.n));
    recall.current = undefined;
    // 报错是上一个角色的，不带过来
    setError(undefined);
  }, [slug]);
  const [skills, setSkills] = useState<{ name: string; description: string }[]>([]);
  /** 发出了、还没轮到的话，按发出的先后。一次只跑一轮（后端也排队），跑完一轮取下一条 */
  const [queue, setQueue] = useState<Queued[]>([]);
  /** 给读屏的：她刚说完的那一句 */
  const [said, setSaid] = useState("");
  /** 正在进行的这一轮的编号：停止按钮按它停，不会停到别的窗口的那一轮 */
  const turnKey = useRef<string>();
  /** 正在生成的回复；null 表示空闲 */
  const [streaming, setStreaming] = useState<string | null>(null);
  /** 正在回复的是哪个角色。回复绑在发出时的角色上：换去看别的角色时，它的流式内容、卡片都不显示在这边 */
  const [replying, setReplying] = useState<string>();
  /** 回复完了、但当时没在看的角色，侧栏上标个点 */
  const [unread, setUnread] = useState<string[]>([]);
  const [error, setError] = useState<string>();
  /** 正在执行的工具；生成中刚画出来的图 */
  const [activity, setActivity] = useState<string>();
  const [liveImages, setLiveImages] = useState<string[]>([]);
  /** 正在生成的这一轮的思考过程 */
  const [liveThinking, setLiveThinking] = useState("");
  /** 这一轮里出现过的确认卡片；decision 有值表示已经回应 */
  /** 这次运行里判出越线的回复，以及越的是哪几条 */
  const busyRef = useRef(false);
  /** 这个窗口里显示着的消息，给全局事件判断「是不是我这边的」用 */
  const messagesRef = useRef<Message[]>([]);
  messagesRef.current = messages;
  const [confirms, setConfirms] = useState<{ id: number; card: Card; role?: string; bg?: boolean; decision?: Decision; edit?: CardEdit }[]>([]);
  const [mood, setMoodState] = useState<Mood>("idle");
  const [bubble, setBubble] = useState({ text: "", on: false });
  const [toast, setToast] = useState({ text: "", on: false });
  const [prefs, setPrefsState] = useState(loadPrefs);
  const [settings, setSettings] = useState(false);
  /** 资料库开没开；version 在每轮对话结束后加一，让它重新读 */
  const [library, setLibrary] = useState(false);
  const [libVersion, setLibVersion] = useState(0);
  /** 正在放大看的图片（路径） */
  const [zoom, setZoom] = useState<string>();
  /** 下一次发给模型的上下文的组成 */
  const [usage, setUsage] = useState<ContextUsage>();
  const [compacting, setCompacting] = useState(false);
  /** 猜的下一句：接在哪条回复后面、是什么 */
  const [suggestion, setSuggestion] = useState<{ after: number; text: string }>();
  /** 用上下键翻看以前发过的话：翻到第几条（0 是最近一条），以及翻之前框里的内容 */
  const recall = useRef<{ at: number; draft: string }>();
  /** 还没做完的任务清单，和正在后台做的事 */
  const [plan, setPlan] = useState<string[]>([]);
  const [jobs, setJobs] = useState<(BackgroundJob & { since: number })[]>([]);
  /** 每秒跳一下，让进行中的任务的用时走起来 */
  const [, setTick] = useState(0);
  const slugRef = useRef<string>();
  slugRef.current = slug;
  const rolesRef = useRef<Role[]>([]);
  rolesRef.current = roles;
  /** 可用的模型名，和这次运行里选的主模型（不存盘，重开应用回到默认的） */
  const [models, setModels] = useState<{ name: string; thinking: boolean }[]>([]);
  const [model, setModel] = useState<string>();
  /** 思考开没开。开关挂在模型选择旁边，只有标了可以开关思考的模型才显示；换模型不改它。记在本机 */
  const [think, setThinkState] = useState(() => {
    try {
      return localStorage.getItem("yori-think") === "1";
    } catch {
      return false;
    }
  });
  /** 开关的状态记在本机，重开应用还在 */
  const setThink = (on: boolean) => {
    setThinkState(on);
    try {
      localStorage.setItem("yori-think", on ? "1" : "0");
    } catch {
      // 存不了就只在这次运行里生效
    }
  };
  const lastDefault = useRef<string>();

  const stage = useRef<HTMLDivElement>(null);
  const portrait = useRef<HTMLButtonElement>(null);
  const input = useRef<HTMLTextAreaElement>(null);
  const log = useRef<HTMLDivElement>(null);
  /** 对话区里包着全部内容的那一层，用来盯高度的变化 */
  const logIn = useRef<HTMLDivElement>(null);
  /** 是不是贴着底部。往上翻了就是 false */
  const stick = useRef(true);
  const lastTop = useRef(0);
  const moodRef = useRef<Mood>("idle");
  const timers = useRef<Record<string, number>>({});
  const pokes = useRef(0);
  const busy = streaming !== null;
  /** 正在看的就是在回复的那个角色：这时才显示流式内容、确认卡片、进度 */
  const live = busy && replying === slug;
  // 当前模型的思考能不能开关：不能的话不管之前选过什么都不发
  const canThink = models.some((m) => m.name === model && m.thinking);
  busyRef.current = busy;
  const current = roles.find((r) => r.slug === slug);
  // 这个角色选的皮肤，记在本地；换角色时读它自己的那一份
  const [skin, setSkinState] = useState("");
  useEffect(() => setSkinState((slug && localStorage.getItem(`yori.skin.${slug}`)) || ""), [slug]);
  const setSkin = (id: string) => {
    if (slug) localStorage.setItem(`yori.skin.${slug}`, id);
    setSkinState(id);
  };
  // 关掉设置时重新读一遍：可能刚在角色编辑器里换过图
  const { sprites, skins, background } = useSprites(slug, skin, settings);
  // 会话列表折叠成只剩头像的一窄条，记在本地
  const [rail, setRailState] = useState(() => localStorage.getItem("yori.roster") === "rail");
  const setRail = (on: boolean) => {
    localStorage.setItem("yori.roster", on ? "rail" : "full");
    setRailState(on);
  };
  // 会话列表：每个角色的头像和最后一条消息。发完一轮、关掉设置后各刷新一次
  const avatars = useAvatars(roles, settings);
  const [previews, setPreviews] = useState<Record<string, Preview>>({});
  useEffect(() => {
    if (busy) return;
    api.previews().then((list) => setPreviews(Object.fromEntries(list.map((p) => [p.role, p])))).catch(() => {});
  }, [roles, busy, settings]);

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
    if (!slug) return;
    setUnread((u) => u.filter((r) => r !== slug));
    // 连着点了几个角色时，晚回来的旧请求不能盖掉现在这个角色的消息
    api.history(slug).then((m) => slugRef.current === slug && setMessages(m)).catch((e) => setError(String(e)));
  }, [slug]);
  // 上下文的组成：换角色、消息有变化（包括标记「不像她」）、设置关掉之后都重新算。这个角色正在生成时不算；
  // 别的角色在生成时照算，不然换过来看到的还是那个角色的
  useEffect(() => {
    if (slug && !settings && (streaming === null || replying !== slug)) api.contextUsage(slug).then((u) => slugRef.current === slug && setUsage(u)).catch(() => {});
  }, [slug, messages, settings, streaming === null, replying]);
  // 设置关掉后预算可能变了，CONTEXT 的读数要跟上
  useEffect(() => {
    if (settings) return;
    api
      .getConfig()
      .then((c) => {
        const names = c.models.map((m) => m.name);
        setModels(c.models.map((m) => ({ name: m.name, thinking: !!m.thinking })));
        // 默认的主模型在设置里被改了，就跟过去；否则选着的模型还在就不动
        const changed = lastDefault.current !== c.default_model;
        lastDefault.current = c.default_model;
        setModel((m) => (!changed && m && names.includes(m) ? m : c.default_model));
      })
      .catch(() => {});
  }, [settings]);
  // 对话区贴住底部：只要没有主动往上翻，内容怎么变高（新消息、流式输出、图片加载完）都跟到最新。
  // 往上翻去看旧消息时就不再跟，翻回底部又接着跟
  const toBottom = () => {
    const el = log.current;
    if (el && stick.current) el.scrollTop = el.scrollHeight;
  };
  useLayoutEffect(toBottom, [messages, streaming, error, activity, liveImages, confirms, plan, jobs, liveThinking]);
  // 图片是后加载的，加载完才撑开高度，那时没有任何状态变化；所以直接盯着内容的高度
  useEffect(() => {
    if (!logIn.current) return;
    const watch = new ResizeObserver(toBottom);
    watch.observe(logIn.current);
    return () => watch.disconnect();
  }, []);
  // 换角色、打开应用：从最新的一条看起
  useEffect(() => {
    stick.current = true;
  }, [slug]);

  // 后台任务：开始/等确认时挂一条进度，结束/取消时去掉；后台确认卡片独立于本轮回复保留；做完后她主动说的话接到对话后面
  useEffect(() => {
    const offJob = api.onBackground((job) => {
      const active = job.state === "waiting" || job.state === "running";
      setJobs((l) => [...l.filter((j) => j.id !== job.id), ...(active ? [{ ...job, since: Date.now() }] : [])]);
      // 做完了提醒一声：结果随后会由她说出来；失败了也要让人知道；主动取消不打扰
      if (!active && job.state !== "cancelled") flash(`${jobLabel(job)}${job.state === "done" ? "做完了" : "没做成"}：${job.title}`);
    });
    const offConfirm = api.onConfirm(({ id, role, card }) => {
      setConfirms((l) => (l.some((c) => c.id === id) ? l : [...l, { id, card, role, bg: true }]));
      if (role !== slugRef.current) {
        const name = rolesRef.current.find((r) => r.slug === role)?.name ?? role;
        flash(`${name}在等你确认，切回去看看`);
      }
    });
    const offResolved = api.onConfirmResolved((id) => setConfirms((l) => l.filter((c) => c.id !== id)));
    const offSuggested = api.onSuggested((s) => s.role === slugRef.current && setSuggestion({ after: s.after, text: s.text }));
    const offSpoke = api.onSpoke((role, message) => {
      if (role !== slugRef.current) return;
      setMessages((m) => [...m, message]);
      if (!busyRef.current) setMood("pleased", 1800);
    });
    return () => {
      void offJob.then((f) => f());
      void offConfirm.then((f) => f());
      void offResolved.then((f) => f());
      void offSuggested.then((f) => f());
      void offSpoke.then((f) => f());
    };
  }, []);
  const runningJobs = jobs.some((j) => j.state === "running");
  useEffect(() => {
    if (!runningJobs) return;
    const t = window.setInterval(() => setTick((n) => n + 1), 1000);
    return () => clearInterval(t);
  }, [runningJobs]);
  // 任务清单：换角色、每一轮开始和结束时重新读（做完了的清单后端不再给）。晚回来的旧请求不盖掉现在这个角色的
  useEffect(() => {
    if (slug) api.plan(slug).then((p) => slugRef.current === slug && setPlan(p)).catch(() => {});
  }, [slug, streaming === null]);

  // 回复之后判断出的情绪反映到立绘上
  useEffect(() => {
    const off = api.onJudged((j) => {
      // 用户已经在说下一句、她已经在想了，就不打断
      // 判定结果是发给所有窗口的：不是这个窗口里的回复就不动立绘
      if (!busyRef.current && j.mood !== "calm" && messagesRef.current.some((m) => m.id === j.id)) setMood(j.mood === "pleased" ? "pleased" : "poke", 2600);
    });
    return () => void off.then((f) => f());
  }, []);

  // 生成中也可以换去看别的角色：回复绑在发出它的角色上，回复完会提示
  function nextRole() {
    if (roles.length < 2) return;
    const i = roles.findIndex((r) => r.slug === slug);
    setSlug(roles[(i + 1) % roles.length].slug);
  }

  // 再开一个窗口：默认是下一个角色，方便同时和两个人聊；只有一个角色时开的还是她
  function newWindow() {
    if (!slug) return;
    const i = roles.findIndex((r) => r.slug === slug);
    api.newWindow(roles[(i + 1) % roles.length]?.slug ?? slug).catch((e) => flash(String(e)));
  }
  // 窗口标题带上角色名，多开时在系统的窗口列表里分得清
  useEffect(() => {
    void getCurrentWindow().setTitle(current ? `${current.name} · Yorishiro` : "Yorishiro").catch(() => {});
  }, [current?.name]);

  // 每次渲染后重新绑定，回调里用到的都是最新的状态
  useEffect(() => {
    const onKey = (e: KeyboardEvent) => {
      const mod = e.metaKey || e.ctrlKey;
      if (e.key === "Escape" && zoom) setZoom(undefined);
      else if (e.key === "Escape" && settings) setSettings(false);
      else if (mod && e.key === "l") {
        // 侧栏收起时先展开
        setLibrary(!library || !prefs.portrait);
        if (!prefs.portrait) setPrefs({ ...prefs, portrait: true });
      }
      else if (mod && e.key === ",") setSettings(!settings);
      else if (mod && e.key === "\\") setPrefs({ ...prefs, portrait: !prefs.portrait });
      else if (mod && e.key === "k") nextRole();
      else if (mod && e.key === "n") newWindow();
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

  // 输入框跟着内容长高，到上限后自己滚动
  useEffect(() => {
    const el = input.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${el.scrollHeight}px`;
  }, [draft]);

  // 输入以 / 开头、还没打空格时，列出名字对得上的技能
  const skillHints = /^\/[a-z0-9-]*$/.test(draft) ? skills.filter((s) => s.name.startsWith(draft.slice(1))) : [];

  /** 粘贴板里有图片就收下，等着随下一句发出去。文字照常粘贴 */
  function onPaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    const files = [...e.clipboardData.files].filter((f) => /^image\/(png|jpeg|webp)$/.test(f.type));
    if (!files.length) return;
    e.preventDefault();
    // 图片在框里只占一个「[图片 #n]」的位置，删掉这几个字就是不发这张
    let room = MAX_PASTED - pasted.filter((p) => draft.includes(imageTag(p.n))).length;
    for (const file of files) {
      if (room-- <= 0) {
        flash(`一次最多发 ${MAX_PASTED} 张图片`);
        break;
      }
      const n = ++pasteNo.current;
      document.execCommand("insertText", false, imageTag(n));
      // 先占上位置（还没读完的 src 是空的），读完再填。读完时换了角色，就填进那个角色存着的草稿
      const owner = slug;
      setPasted((l) => [...l, { n, src: "" }]);
      const reader = new FileReader();
      reader.onload = () => {
        const fill = (l: { n: number; src: string }[]) => l.map((p) => (p.n === n && !p.src ? { ...p, src: String(reader.result) } : p));
        if (slugRef.current === owner) setPasted(fill);
        else if (owner && drafts.current[owner]) drafts.current[owner] = { ...drafts.current[owner], pasted: fill(drafts.current[owner].pasted) };
      };
      reader.readAsDataURL(file);
    }
  }

  /** 发出去：先进队列。她正在回复（不管是谁）时就排着，轮到了再发 */
  function send(e: FormEvent) {
    e.preventDefault();
    const kept = pasted.filter((p) => draft.includes(imageTag(p.n)));
    if (kept.some((p) => !p.src)) {
      flash("图片还在读，稍等一下再发");
      return;
    }
    const text = kept.reduce((t, p) => t.replace(imageTag(p.n), ""), draft).trim();
    const images = kept.map((p) => p.src);
    if ((!text && !images.length) || !slug) return;
    stick.current = true;
    setDraft("");
    setPasted([]);
    pasteNo.current = 0;
    setSuggestion(undefined);
    recall.current = undefined;
    setError(undefined);
    // 模型和思考开关按发出时的算
    setQueue((q) => [...q, { key: Date.now() + Math.random(), role: slug, text, images, model, think: canThink ? think : undefined }]);
  }

  // 空闲了就取队首的那条去跑。取出和标成忙在同一次渲染里，不会取两次
  useEffect(() => {
    if (busy || !queue.length) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    void run(next);
  }, [busy, queue]);

  async function run({ key, role: target, text, images, model, think }: Queued) {
    // 这一轮属于发出时的角色。中途换去看别的角色，下面的事件都只认它
    const here = () => slugRef.current === target;
    const name = roles.find((r) => r.slug === target)?.name ?? target;
    setReplying(target);
    turnKey.current = String(key);
    setStreaming("");
    setLiveThinking("");
    if (here()) {
      setMood("think");
      setMessages((m) => [
        ...m,
        { id: -Date.now(), sender: "user", content: text, in_context: true, created_at: Date.now() / 1000, tools: [], images, thinking: "", model: "", steps: "" },
      ]);
    }
    let talking = false;
    try {
      await api.send(String(key), target, text, model, images, think, (ev) => {
        if (ev.type === "delta") {
          if (!talking && here()) setMood("talk");
          talking = true;
          setStreaming((s) => (s ?? "") + ev.text);
        } else if (ev.type === "thinking") {
          setLiveThinking((t) => t + ev.text);
        } else if (ev.type === "tool") {
          // 办事的时候她在想，不在说
          setActivity(ev.status === "start" ? ev.name : undefined);
          // 任务清单更新了，直接显示新的（清单是按角色的，没在看她就等换回来时再读）
          if (ev.args && here()) {
            try {
              setPlan(String(JSON.parse(ev.args).steps ?? "").split("\n").map((l) => l.trim().replace(/^- /, "")).filter((l) => /^\[[ xX]\]/.test(l)));
            } catch {
              // 参数不是合法的 JSON 时后端已经报错给模型了，这里不用管
            }
          }
          if (ev.status === "start" && here()) setMood("think");
        } else if (ev.type === "image") setLiveImages((l) => [...l, ev.b64]);
        else if (ev.type === "confirm") {
          setConfirms((l) => [...l, { id: ev.id, card: ev.card }]);
          if (!here()) flash(`${name}在等你确认，切回去看看`);
        } else if (here()) {
          setMessages((m) => [...m, ev.message]);
          setSaid(`${name}：${ev.message.content}`);
        }
        else {
          // 没在看她：不往当前对话里接，只提示一声、侧栏标个点。换回去时从后端重新读
          setUnread((u) => (u.includes(target) ? u : [...u, target]));
          flash(`${name}回复了`);
        }
      });
      // 一个字都没收到就被停止时，直接回到平静
      if (here()) setMood(talking ? "pleased" : "idle", talking ? 1400 : undefined);
    } catch (e) {
      if (here()) setError(String(e));
      else flash(`${name}没回复成：${e}`);
      setMood("idle");
    } finally {
      // 界面上先放的那句话换成库里的：排着队就被停掉的那句没存，也就不再显示
      if (here()) api.history(target).then((m) => slugRef.current === target && setMessages(m)).catch(() => {});
      turnKey.current = undefined;
      setStreaming(null);
      setReplying(undefined);
      setActivity(undefined);
      setLiveImages([]);
      setLiveThinking("");
      // 后台任务的卡片不随这一轮结束清掉，留到用户点为止
      setConfirms((l) => l.filter((c) => c.bg));
      setLibVersion((v) => v + 1);
    }
  }

  function decide(id: number, decision: Decision) {
    // 卡片上改过的内容（画图的提示词）随确认一起送回
    const edit = decision === "deny" ? undefined : confirms.find((c) => c.id === id)?.edit;
    setConfirms((l) => l.map((c) => (c.id === id ? { ...c, decision } : c)));
    api.resolveConfirm(id, decision, edit).catch((e) => flash(String(e)));
  }

  /** 「不像她」：这条回复保留，但不再发给模型；再点一次撤销 */
  async function toggleContext(m: Message) {
    try {
      await api.setInContext(m.id, !m.in_context);
      setMessages((all) => all.map((x) => (x.id === m.id ? { ...x, in_context: !m.in_context } : x)));
      if (m.in_context) setMood("poke", 1900);
    } catch (e) {
      flash(String(e));
    }
  }

  // 以前发过的话，最近的在前，连着重复的只留一条
  const sent = messages.filter((m) => m.sender === "user" && m.content).map((m) => m.content).reverse().filter((c, i, all) => c !== all[i - 1]);
  const lastReply = [...messages].reverse().find((m) => m.sender === "assistant")?.id;
  // 猜的下一句只在它接着的那条回复还是最新一条、而且没在生成时才显示
  const hint = !busy && suggestion && suggestion.after === lastReply ? suggestion.text : "";
  const title = (slug ?? "").toUpperCase();

  return (
    <>
      <div id="stage" ref={stage} data-portrait={prefs.portrait ? "on" : "off"} data-roster={rail ? "rail" : "full"} data-mood={mood}>
        <nav className="roster" aria-label="对话">
          <header>
            <b>对话</b>
            <button className="gear still" aria-expanded={!rail} aria-label={rail ? "展开对话列表" : "折叠对话列表"} title={rail ? "展开对话列表" : "折叠对话列表"} onClick={() => setRail(!rail)}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <rect x="3" y="4" width="18" height="16" rx="3" /><path d="M9 4v16" />
              </svg>
            </button>
            <button className="gear still" aria-label="新开一个对话窗口" title="新开一个对话窗口（⌘N）" onClick={newWindow}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
                <path d="M12 5v14M5 12h14" />
              </svg>
            </button>
          </header>
          <ul>
            {roles.map((r) => {
              const on = r.slug === slug;
              // 当前角色用界面上的消息，比后端的预览新
              const last = on && messages.length ? messages[messages.length - 1] : previews[r.slug];
              const text = busy && r.slug === replying ? "正在输入…" : queue.some((q) => q.role === r.slug) ? "排队中…" : last ? (last.content.replace(/旁白\s*[:：]\s*/g, "").replace(/\s+/g, " ").trim() || "[图片]") : r.description;
              return (
                <li key={r.slug}>
                  <button aria-current={on ? "true" : undefined} title={rail ? r.name : undefined} onClick={() => setSlug(r.slug)}>
                    <span className="av">{avatars[r.slug] ? <img src={avatars[r.slug]} alt="" /> : r.name.slice(0, 1)}</span>
                    {unread.includes(r.slug) && <><i className="unread" aria-hidden /><span className="sr">有新回复</span></>}
                    <span className="who">
                      <b>{r.name}</b>
                      {last && <time>{stamp(last.created_at)}</time>}
                      <small>{text}</small>
                    </span>
                  </button>
                </li>
              );
            })}
          </ul>
        </nav>

        <aside className="device" aria-label="角色">
          <div className="device-in">
            <div className="tag">
              <span className="tabs" role="tablist">
                <button role="tab" aria-selected={!library} onClick={() => setLibrary(false)}>角色</button>
                <button role="tab" aria-selected={library} title="⌘L" onClick={() => setLibrary(true)}>资料库</button>
              </span>
              <span className="live"><i />LIVE</span>
            </div>

            <Library
              role={slug}
              open={library && prefs.portrait}
              version={libVersion}
              onZoom={setZoom}
              onJump={(id) => {
                const el = document.getElementById(`m${id}`);
                el?.scrollIntoView({ block: "center", behavior: "smooth" });
                el?.classList.remove("found");
                void el?.offsetWidth;
                el?.classList.add("found");
              }}
              toast={flash}
            />
            <div className="persona" hidden={library}>
            <div className={sprites.idle ? "slab art" : "slab"} style={background ? ({ "--art-bg": background } as CSSProperties) : undefined}>
              <button id="portrait" ref={portrait} aria-label={`戳一下${current?.name ?? ""}`} onClick={poke}>
                {sprites.idle ? <Sprite sprites={sprites} mood={mood} /> : <Face />}
              </button>
              <div id="bubble" role="status" className={bubble.on ? "on" : ""}>{bubble.text}</div>
            </div>
            {skins.length > 1 && (
              <div className="skins" role="radiogroup" aria-label="皮肤">
                {skins.map((s) => (
                  <button key={s.id} role="radio" aria-checked={s.id === skin} onClick={() => setSkin(s.id)}>{s.name}</button>
                ))}
              </div>
            )}

            {/* 点阵字体只有拉丁字母，大字用目录名；名字太长就缩小 */}
            <h2 className="name" style={{ fontSize: Math.min(92, 560 / Math.max(1, title.length)) }}>
              {title}
              <small>{[current?.name, current?.description].filter(Boolean).join(" · ")}</small>
            </h2>

            {usage && (
              <Context
                usage={usage}
                busy={busy || compacting}
                onCompact={async () => {
                  if (!slug) return;
                  setCompacting(true);
                  try {
                    const n = await api.compact(slug);
                    flash(n ? `压缩了 ${n} 条，之后靠摘要` : "没有可以压缩的");
                    setUsage(await api.contextUsage(slug));
                  } catch (e) {
                    flash(String(e));
                  } finally {
                    setCompacting(false);
                  }
                }}
              />
            )}

            <ul className="specs">
              <li><span>MOOD</span><i /><span id="mood">{MOODS[mood]}</span></li>
              <li><span>MESSAGES</span><i /><span>{messages.length} 条</span></li>
            </ul>
            </div>
          </div>
        </aside>

        <main className="chat">
          <div className="bar">
            <h1>
              <button onClick={nextRole} title={roles.length > 1 ? "切换角色（⌘K）" : undefined}>{title}</button>
            </h1>
            <span className="sub"><i />主线对话</span>
            {models.length > 0 && (
              // 模型和它的思考开关是一个控件：开关只在当前模型标了「可以开关思考」时出现
              <span className="model-group">
                <select className="model-pick" aria-label="主模型" title="这次对话用的主模型" value={model ?? ""} onChange={(e) => setModel(e.target.value)}>
                  {models.map((m) => <option key={m.name}>{m.name}</option>)}
                </select>
                {canThink && (
                  <button
                    className="think"
                    role="switch"
                    aria-checked={think}
                    title={think ? "思考开着：先推理再回复，慢一些" : "思考关着：直接回复"}
                    onClick={() => setThink(!think)}
                  >
                    思考<i aria-hidden="true" />
                  </button>
                )}
              </span>
            )}
            <span className="mini" aria-hidden="true">
              <svg viewBox="0 0 34 18">
                <g className="mm mm-idle" fill="#F6F6F2"><rect x="5" y="4" width="8" height="8" rx="1.5" /><rect x="21" y="4" width="8" height="8" rx="1.5" /></g>
                <g className="mm mm-think" fill="#F6F6F2"><rect x="5" y="3" width="8" height="4" rx="1.5" /><rect x="21" y="3" width="8" height="4" rx="1.5" /></g>
                <g className="mm mm-talk" fill="#F6F6F2"><rect x="5" y="4" width="8" height="8" rx="1.5" /><rect x="21" y="4" width="8" height="8" rx="1.5" /><rect x="14" y="14" width="6" height="3" rx="1.5" /></g>
                <g className="mm mm-poke" fill="var(--red)"><rect x="5" y="7" width="8" height="3" rx="1.5" /><rect x="21" y="7" width="8" height="3" rx="1.5" /></g>
              </svg>
            </span>
            <button className="toggle" aria-pressed={prefs.portrait} aria-label={prefs.portrait ? "收起侧栏" : "展开侧栏"} title={prefs.portrait ? "收起侧栏" : "展开侧栏"} onClick={() => setPrefs({ ...prefs, portrait: !prefs.portrait })}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
                <path d="M2 12s3.6-7 10-7 10 7 10 7-3.6 7-10 7S2 12 2 12z" /><circle cx="12" cy="12" r="3" /><path className="slash" d="M4 4l16 16" />
              </svg>
              <span>{prefs.portrait ? "收起侧栏" : "展开侧栏"}</span>
            </button>
            <button className="gear still new" aria-label="新开一个对话窗口" title="新开一个对话窗口（⌘N）" onClick={newWindow}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
                <path d="M12 5v14M5 12h14" />
              </svg>
            </button>
            <button className="gear" aria-label="设置" onClick={() => setSettings(true)}>
              <svg width="18" height="18" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" aria-hidden="true">
                <path d="M4 7h9M17 7h3M4 17h3M11 17h9" /><circle cx="15" cy="7" r="2.2" /><circle cx="9" cy="17" r="2.2" />
              </svg>
            </button>
          </div>

          {/* 读屏只在一轮说完时读她这句话，不跟着流式输出一段一段地读 */}
          <div className="sr" aria-live="polite">{said}</div>
          <div
            id="log"
            ref={log}
            onScroll={(e) => {
              const el = e.currentTarget;
              // 到了底部附近就贴住；只有位置真的往上走了才算是在翻旧消息。
              // 内容变高也会触发滚动事件，但那时位置不会往上走，不能因此松开
              if (el.scrollHeight - el.scrollTop - el.clientHeight < 80) stick.current = true;
              else if (el.scrollTop < lastTop.current - 1) stick.current = false;
              lastTop.current = el.scrollTop;
            }}
          >
            <div className="log-in" ref={logIn}>
            {messages.map((m, i) => (
              <Fragment key={m.id}>
                {(i === 0 || day(messages[i - 1].created_at) !== day(m.created_at)) && (
                  <div className="day">{day(m.created_at)}</div>
                )}
                {m.sender === "user" ? (
                  <>
                    {m.images.length > 0 && (
                      <div id={`m${m.id}`} className="sent-imgs">{m.images.map((p) => <ToolImage key={p} path={p} onZoom={setZoom} fold={prefs.foldImages} />)}</div>
                    )}
                    {m.content && <div className="msg me">{m.content}</div>}
                  </>
                ) : (
                  <div className={m.id === lastReply ? "turn last" : "turn"} title={m.model ? `模型：${m.model}` : undefined}>
                    {m.thinking && <Thought text={m.thinking} />}
                    <Reply text={m.content} id={`m${m.id}`} out={!m.in_context} />
                    <Tools tools={m.tools} onZoom={setZoom} fold={prefs.foldImages} />
                    {m.steps && <Thought text={m.steps} label="编排过程" />}
                    <button className="unlike" disabled={busy} onClick={() => toggleContext(m)}>
                      {m.in_context
                        ? `这句不像${current?.name ?? "她"}`
                        : "已标记，不再发给模型 · 撤销"}
                    </button>
                  </div>
                )}
              </Fragment>
            ))}
            {live && liveThinking && <Thought text={liveThinking} live />}
            {live && streaming && <Reply text={streaming} />}
            {/* 这一轮没结束就一直亮着：模型在写工具参数、在两段话之间停顿时都没有别的东西可看。工具在跑时有它自己的进度行；只受本轮阻塞卡片影响 */}
            {live && !activity && !confirms.some((c) => !c.decision && !c.bg) && (
              <div className="msg her typing" role="status" aria-label={`${current?.name ?? "她"}正在回复`}><i /><i /><i /></div>
            )}
            {live && liveImages.map((b64, i) => <Fold key={i} on={prefs.foldImages}><span className="msg-img"><img src={`data:image/png;base64,${b64}`} alt="生成的图片" /></span></Fold>)}
            {queue.filter((q) => q.role === slug).map((q) => (
              <div className="queued" key={q.key}>
                <div className="msg me">{q.text}{q.images.length > 0 && `${q.text ? " " : ""}[图片×${q.images.length}]`}</div>
                <small>
                  {busy && replying !== slug ? `排队中，等${roles.find((r) => r.slug === replying)?.name ?? "别人"}说完` : "排队中"}
                  <button type="button" onClick={() => setQueue((l) => l.filter((x) => x.key !== q.key))}>撤回</button>
                </small>
              </div>
            ))}
            {plan.length > 0 && (
              <div className="plan">
                <ol aria-label="任务清单">
                  {plan.map((line, i) => {
                    const done = /^\[[xX]\]/.test(line);
                    return <li key={i} className={done ? "done" : ""}><i aria-hidden="true" />{line.slice(3).trim()}<span className="sr">{done ? "（已完成）" : "（未完成）"}</span></li>;
                  })}
                </ol>
                <button type="button" className="plan-x" aria-label="关掉任务清单" title="关掉任务清单" onClick={() => slug && api.clearPlan(slug).then(() => setPlan([]), (e) => setError(String(e)))}>×</button>
              </div>
            )}
            {live && activity && !confirms.some((c) => !c.decision && !c.bg) && <div className="tool-live"><i />正在{toolName(activity)}…</div>}
            {/* 答过的卡片收起来；后台画图卡片按角色固定留在对话流底部，未点前继续发消息也一直可见 */}
            {confirms.filter((c) => !c.decision && (c.bg ? c.role === slug : live)).map(({ id, card, decision, edit }) => (
              <section className="card" key={id} aria-label={`系统：${card.title}前确认`}>
                <header><span>SYSTEM</span><span>{card.risk === "external" ? "每次都要确认" : "执行前确认"}</span></header>
                <strong>{card.title}</strong>
                {card.lines.map(([label, value], n) =>
                  card.editable && n === 0 ? (
                    <label key={label} className="card-edit">
                      <b>{label}</b>
                      <textarea
                        rows={5}
                        spellCheck={false}
                        value={edit?.prompt ?? value}
                        onChange={(e) => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, edit: { ...c.edit, prompt: e.target.value } } : c)))}
                      />
                    </label>
                  ) : (
                    <p key={label}>
                      <b>{label}</b>
                      <span>
                        {value}
                        {card.editable && label === "中文" && edit?.prompt !== undefined && edit.prompt !== card.lines[0][1] && <small className="card-note">英文改过了，这段中文只是原来的意思</small>}
                      </span>
                    </p>
                  ),
                )}
                {card.sizes.length > 0 && (
                  <div className="card-sizes"><b>规格</b>
                    <div className="seg" role="group" aria-label="规格">
                      {card.sizes.map(([v, name]) => (
                        <button key={v} type="button" title={v} aria-pressed={(edit?.size ?? card.size) === v} onClick={() => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, edit: { ...c.edit, size: v } } : c)))}>{name}</button>
                      ))}
                    </div>
                  </div>
                )}
                {card.resolutions.length > 0 && (
                  <div className="card-sizes"><b>清晰度</b>
                    <div className="seg" role="group" aria-label="清晰度">
                      {card.resolutions.map((r) => (
                        <button key={r} type="button" aria-pressed={(edit?.resolution ?? card.resolution) === r} onClick={() => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, edit: { ...c.edit, resolution: r } } : c)))}>{r}</button>
                      ))}
                    </div>
                  </div>
                )}
                <div className="acts">
                  <button disabled={!!decision} onClick={() => decide(id, "deny")}>{decision === "deny" ? "已取消" : "取消"}</button>
                  {card.can_always && (
                    <button disabled={!!decision} onClick={() => decide(id, "always")}>{decision === "always" ? "已确认，以后不再问" : "以后不再问"}</button>
                  )}
                  <button data-confirm="" disabled={!!decision} onClick={() => decide(id, "approve")}>{decision === "approve" ? "已确认" : "确认"}</button>
                </div>
              </section>
            ))}
            {error && <div className="err-line">{error}</div>}
            </div>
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
          {/* 这个角色后台正在做的事：固定在输入框上方，不随对话滚走。各角色各看各的 */}
          {jobs.some((j) => j.role === slug) && (
            <ul className="jobs" role="status" aria-label="后台任务">
              {jobs.filter((j) => j.role === slug).map((j) => {
                const sec = Math.floor((Date.now() - j.since) / 1000);
                return (
                  <li key={j.id}>
                    <details>
                      <summary title="点开看全部参数">
                        <i aria-hidden="true" />
                        <b>{jobLabel(j)}{j.state === "waiting" ? "等你确认" : `正在${j.kind === "image" ? "画" : "办"}`}</b>
                        <span>{j.title}</span>
                        {j.state !== "waiting" && <time>{Math.floor(sec / 60)}:{String(sec % 60).padStart(2, "0")}</time>}
                      </summary>
                      <pre>{j.detail}</pre>
                    </details>
                  </li>
                );
              })}
            </ul>
          )}
          <form id="composer" onSubmit={send}>
            <label htmlFor="input">TO {title}</label>
            <textarea
              id="input"
              ref={input}
              autoFocus
              autoComplete="off"
              rows={1}
              value={draft}
              placeholder={hint ? `${hint}　　⇥ Tab` : current ? `对${current.name}说点什么` : ""}
              onPaste={onPaste}
              onKeyDown={(e) => {
                // Tab 补全成第一个匹配的技能；框是空的、有猜到的下一句时，填进去
                if (e.key === "Tab" && skillHints.length) {
                  e.preventDefault();
                  setDraft(`/${skillHints[0].name} `);
                } else if (e.key === "Tab" && !draft && hint) {
                  e.preventDefault();
                  setDraft(hint);
                }
                // 上下键翻看以前发过的话。只在框是空的、或者正在翻（翻出来的那条还没被改过）的时候接管；
                // 自己打了字或者改了翻出来的内容，上下键就还是移动光标
                const el = e.currentTarget;
                const browsing = recall.current !== undefined && draft === sent[recall.current.at];
                if (e.key === "ArrowUp" && (browsing || (draft === "" && !el.value.slice(0, el.selectionStart).includes("\n")))) {
                  const at = browsing ? recall.current!.at + 1 : 0;
                  if (at < sent.length) {
                    e.preventDefault();
                    recall.current = { at, draft: browsing ? recall.current!.draft : draft };
                    setDraft(sent[at]);
                  }
                } else if (e.key === "ArrowDown" && browsing) {
                  e.preventDefault();
                  const at = recall.current!.at - 1;
                  // 翻过最近一条就回到翻之前框里的内容
                  setDraft(at < 0 ? recall.current!.draft : sent[at]);
                  recall.current = at < 0 ? undefined : { ...recall.current!, at };
                }
                // 回车发送，Shift+回车换行。输入法正在选字时的回车是确认候选，不发送
                if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && e.keyCode !== 229) {
                  e.preventDefault();
                  e.currentTarget.form?.requestSubmit();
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
            {live && !draft.trim() ? (
              <button type="button" className="stop" aria-label="停止生成" onClick={() => turnKey.current && api.cancel(turnKey.current)}>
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
      {zoom && <Zoom path={zoom} onClose={() => setZoom(undefined)} />}

      <Settings
        open={settings}
        onClose={() => setSettings(false)}
        prefs={prefs}
        setPrefs={setPrefs}
        roles={roles}
        slug={slug}
        busy={busy}
        onSwitch={setSlug}
        onReset={() => {
          setMessages([]);
          setPlan([]);
          setSuggestion(undefined);
          setLibVersion((v) => v + 1);
        }}
        reloadRoles={reloadRoles}
        toast={flash}
      />
      <div id="toast" role="status" className={toast.on ? "on" : ""}><i />{toast.text}</div>
    </>
  );
}

const CONTEXT_COLORS = ["var(--ink)", "#C7791A", "#1F3FE0", "#0A7D4B", "#B5179E", "#9A9A94", "var(--red)"];
const tokens = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));

/** 侧栏里的上下文组成：下一次发给模型的内容由哪几部分构成、各占多少。 */
function Context({ usage, busy, onCompact }: { usage: ContextUsage; busy: boolean; onCompact: () => void }) {
  const total = usage.parts.reduce((n, p) => n + p[1], 0) || 1;
  const history = usage.parts[usage.parts.length - 1][1];
  const pct = (n: number) => `${Math.round((n / total) * 100)}%`;
  return (
    <section className="ctx" aria-label="上下文">
      <header>
        <span>CONTEXT</span>
        <b>≈ {tokens(total)} / {tokens(usage.limit)}</b>
        <button disabled={busy || !usage.compactable} title={usage.compactable ? `把较早的 ${usage.compactable} 条并进摘要，只留最近几条原文` : "只剩最近几条，没有可以压缩的"} onClick={onCompact}>
          压缩
        </button>
      </header>
      {/* 条的总长是上限，没用到的部分留空，一眼看得出离上限还有多远 */}
      <div className="usage" role="img" aria-label={`用了上限的 ${Math.round((total / usage.limit) * 100)}%。${usage.parts.map(([name, n]) => `${name} ${pct(n)}`).join("，")}`}>
        {usage.parts.map(([name, n], i) => n > 0 && <i key={name} style={{ flexGrow: n, background: CONTEXT_COLORS[i] }} />)}
        {total < usage.limit && <i style={{ flexGrow: usage.limit - total, background: "none" }} />}
      </div>
      <ul>
        {usage.parts.map(([name, n], i) => (
          <li key={name}>
            <i style={{ background: CONTEXT_COLORS[i] }} />
            <span>{name}</span>
            <span>{tokens(n)}</span>
            <b>{pct(n)}</b>
          </li>
        ))}
      </ul>
      <p>
        历史 {tokens(history)} / {tokens(usage.budget)}
        {usage.in_window < usage.messages ? `，${usage.messages} 条里最近 ${usage.in_window} 条是原文，更早的靠摘要` : `，${usage.messages} 条都是原文`}
      </p>
    </section>
  );
}

/** 思考过程。生成中展开着、跟着滚到最新；生成完收起来，点一下再看。 */
function Thought({ text, live, label = "思考过程" }: { text: string; live?: boolean; label?: string }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (live) box.current?.scrollTo(0, box.current.scrollHeight);
  }, [text, live]);
  return (
    <details className="thought" open={live || undefined}>
      <summary>{live ? "思考中…" : label}</summary>
      <div ref={box}>{text}</div>
    </details>
  );
}

/** 一条回复下面：生成的图片，和默认收起的工具调用记录。 */
function Tools({ tools, onZoom, fold }: { tools: ToolRecord[]; onZoom: (path: string) => void; fold?: boolean }) {
  if (!tools.length) return null;
  return (
    <>
      {tools.map((t, i) => t.image && <ToolImage key={i} path={t.image} onZoom={onZoom} fold={fold} />)}
      <details className="tools">
        <summary>调用了 {tools.length} 次工具</summary>
        <ul>
          {tools.map((t, i) => (
            <li key={i} className={t.status}>
              <b>{toolName(t.name)}</b> {STATUS[t.status]}{t.confirmed ? " · 你确认过" : t.name === "run_shell" && t.status !== "cancelled" ? " · 免确认" : ""}
              <code>{t.args}</code>
              {t.status === "error" && <span>{t.result}</span>}
            </li>
          ))}
        </ul>
      </details>
    </>
  );
}

function ToolImage({ path, onZoom, fold }: { path: string; onZoom: (path: string) => void; fold?: boolean }) {
  const url = useImage(path);
  // 图片被删了或挪走了就不显示，调用记录里还看得到
  return url ? (
    <Fold on={fold}>
      <button className="msg-img" aria-label="放大图片" onClick={() => onZoom(path)}><img src={url} alt="生成的图片" /></button>
    </Fold>
  ) : null;
}

/** 图片可以在对话里单独展开、收起。`on` 是设置里的默认值：开着就先折叠，改了设置所有图跟着回到默认。 */
function Fold({ on, children }: { on?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(!on);
  useEffect(() => setOpen(!on), [on]);
  if (!open) return <button className="msg-img folded" onClick={() => setOpen(true)}>图片已折叠 · 点开看</button>;
  return (
    <span className="fold">
      {children}
      <button className="unfold" onClick={() => setOpen(false)}>收起</button>
    </span>
  );
}

/** 放大看一张图，点任意位置或按 Esc 关掉。 */
function Zoom({ path, onClose }: { path: string; onClose: () => void }) {
  const url = useImage(path);
  return <div className="zoom" role="dialog" aria-label="图片" onClick={onClose}>{url && <img src={url} alt="生成的图片" />}</div>;
}

const SPRITES = ["idle", "blink", "think", "poke", "pleased", "listen", "talk"] as const;
type Sprites = Partial<Record<(typeof SPRITES)[number], string>>;

interface Skin {
  /** 默认皮肤是空串，其余是 `skins/` 下的目录名 */
  id: string;
  name: string;
}

/**
 * 角色的立绘。`sprites/` 是默认皮肤，`skins/<目录名>/` 是其余的皮肤，里面的文件名相同：
 * 按状态命名的图，外加可选的 `skin.json`（`{ "name": 显示的名字, "background": 面板背景的 CSS }`）。
 * 选中的皮肤没有 `idle.png` 时用默认皮肤；默认皮肤也没有就拿 `avatar.png` 当平静那张；都没有时界面显示点阵脸。
 */
function useSprites(slug: string | undefined, skin: string, refresh: unknown): { sprites: Sprites; skins: Skin[]; background?: string } {
  const empty = { sprites: {}, skins: [] };
  const [state, setState] = useState<{ sprites: Sprites; skins: Skin[]; background?: string }>(empty);
  useEffect(() => {
    if (!slug) return setState(empty);
    let live = true;
    const urls: string[] = [];
    (async () => {
      const files = await api.roleFiles(slug);
      const dirOf = (id: string) => (id ? `skins/${id}/` : "sprites/");
      const ids = ["", ...new Set(files.map((f) => /^skins\/([^/]+)\/idle\.png$/.exec(f)?.[1]).filter((id): id is string => !!id))].filter((id) => files.includes(`${dirOf(id)}idle.png`));
      const meta = async (id: string): Promise<{ name?: string; background?: string }> => {
        if (!files.includes(`${dirOf(id)}skin.json`)) return {};
        try {
          return JSON.parse(new TextDecoder().decode(await api.readRoleFile(slug, `${dirOf(id)}skin.json`)));
        } catch {
          return {};
        }
      };
      const metas = await Promise.all(ids.map(meta));
      const skins = ids.map((id, i) => ({ id, name: metas[i].name || id || "默认" }));
      const at = Math.max(0, ids.indexOf(skin));
      const dir = dirOf(ids[at] ?? "");
      const named = SPRITES.filter((n) => files.includes(`${dir}${n}.png`)).map((n) => [n, `${dir}${n}.png`] as const);
      const list = ids.length ? named : files.includes("avatar.png") ? [["idle", "avatar.png"] as const] : [];
      const sprites: Sprites = {};
      for (const [name, path] of list) {
        const url = URL.createObjectURL(new Blob([await api.readRoleFile(slug, path)], { type: "image/png" }));
        urls.push(url);
        sprites[name] = url;
      }
      if (live) setState({ sprites, skins, background: metas[at]?.background });
      else urls.forEach((u) => URL.revokeObjectURL(u));
    })().catch(() => live && setState(empty));
    return () => {
      live = false;
      urls.forEach((u) => URL.revokeObjectURL(u));
    };
  }, [slug, skin, refresh]);
  return state;
}

type Preview = Awaited<ReturnType<typeof api.previews>>[number];

/** 会话列表里的时间：今天的显示几点几分，更早的显示几月几日 */
const stamp = (unix: number) => {
  const d = new Date(unix * 1000);
  return d.toDateString() === new Date().toDateString() ? d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false }) : `${d.getMonth() + 1}月${d.getDate()}日`;
};

/**
 * 静态图立绘：每个状态一张图叠在一起，只显示当前那张，换状态时淡入淡出。
 * 整张图的浮动、摇摆由 #stage 上的 data-mood 通过 CSS 决定。这个状态没有图时用平静那张。
 */
function Sprite({ sprites, mood }: { sprites: Sprites; mood: Mood }) {
  const shown = sprites[mood] ? mood : "idle";
  const [blink, setBlink] = useState(false);
  // 眨眼：只在显示平静那张时，隔几秒把闭眼图叠上去一下
  useEffect(() => {
    if (shown !== "idle" || !sprites.blink) return;
    let timer = 0;
    const wait = () => {
      timer = window.setTimeout(() => {
        setBlink(true);
        timer = window.setTimeout(() => {
          setBlink(false);
          wait();
        }, 140);
      }, 2600 + Math.random() * 3400);
    };
    wait();
    return () => {
      clearTimeout(timer);
      setBlink(false);
    };
  }, [shown, sprites.blink]);
  return (
    <div className="sprite">
      <div className="sprite-in">
        {(Object.keys(MOODS) as Mood[]).map((m) => sprites[m] && <img key={m} src={sprites[m]} className={m === shown ? "on" : ""} alt="" draggable={false} />)}
        {sprites.blink && <img src={sprites.blink} className={blink ? "blink on" : "blink"} alt="" draggable={false} />}
      </div>
    </div>
  );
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
