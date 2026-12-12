import { ClipboardEvent, CSSProperties, FormEvent, Fragment, memo, ReactNode, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, BackgroundJob, Card, CardEdit, ContextUsage, Decision, FailedTask, Message, Role, StreamEvent, ToolRecord } from "./api";
import Settings, { Prefs } from "./Settings";
import { Reply } from "./Rich";
import Library, { useImage, useInView } from "./Library";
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
const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
type PastedImg = { id: number; n: number; src: string };
/** 对话流底部展示的失败决策卡片（按角色保留，直到重试、直画或忽略） */
type FailedItem = FailedTask & { id: number; role: string; workerModel: string; sourceMessageId?: number; stepIndex: number; turnToken?: string; narrator?: boolean; anchorMessageId?: number };
type ParsedFailedStep = FailedTask & { stepIndex: number; resolved?: string };
/** 排着队、还没发出去的一句话。模型和思考开关按发出时的算 */
type Queued = { key: number; role: string; text: string; images: string[]; model?: string; think?: boolean; narrator?: boolean };
type ConfirmItem = { id: number; card: Card; role?: string; bg?: boolean; decision?: Decision; edit?: CardEdit; refineText?: string; refineModel?: string; refining?: boolean; refineErr?: string };
const imageTag = (n: number) => `[图片 #${n}]`;
const jobLabel = (j: { kind: string }) => (j.kind === "image" ? "后台画图" : "帮手");
const STATUS = { ok: "完成", error: "出错", cancelled: "已取消" };

const IMAGE_TASK_RE = /\b(draw|redraw|paint|sketch|picture|photo|photos|image|images|portrait|film still|macro shot|close-up)\b|画图|画一张|出图|生图|照片|特写/i;
const isImageTask = (t: Pick<FailedTask, "her" | "task">) => t.her || IMAGE_TASK_RE.test(t.task);
/** 去掉旁白回复正文里残留的 [旁白] / 【旁白】 前缀（上方已有统一「旁白 · 角色无感」标签，保留用于场景排版的「旁白：」） */
const stripNarratorTag = (text: string) => text.replace(/^(?:\s*(?:\[旁白(?:回复)?\]|【旁白(?:回复)?】)[:：\s]*)+/, "");

/** 拆出结尾的 `\n[已处理：...]` 持久化状态标记 */
function splitResolvedFooter(text: string): { body: string; resolved?: string } {
  const m = text.trimEnd().match(/([\s\S]*?)\n\[已处理：([^\n]+)\]$/);
  return m ? { body: m[1].trim(), resolved: m[2].trim() } : { body: text.trim() };
}

/** 从历史消息的 `steps` 文本里解析出「调了 0 次工具」的失败步骤，保留它在 steps 里的真实索引与已处理状态 */
function parseFailedSteps(steps: string): ParsedFailedStep[] {
  if (!steps || !steps.includes("调了 0 次工具")) return [];
  const out: ParsedFailedStep[] = [];
  const blocks = steps.split(/\n\n(?=\d+\.\s+交给)/);
  blocks.forEach((rawBlock, stepIndex) => {
    const { body, resolved } = splitResolvedFooter(rawBlock);
    const m = body.match(/^\d+\.\s+交给(.+?)，调了 0 次工具\n(?:引用消息：([^\n]*)\n)?任务：([\s\S]*?)\n结果：([\s\S]*)$/);
    if (!m) return;
    const [, who, refStr = "", taskRaw, reasonRaw] = m;
    const refs = [...refStr.matchAll(/#(\d+)/g)].map((x) => Number(x[1]));
    const task = taskRaw.trim();
    const reason = reasonRaw.trim() || "办事模型未调用任何工具";
    out.push({ task, who: who.trim(), reason, her: IMAGE_TASK_RE.test(task), private: true, refs, stepIndex, resolved });
  });
  return out;
}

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
  // 新开的窗口由地址指定角色；否则回到上次退出前在聊的那个
  const isChildWindow = useRef(!!new URLSearchParams(location.search).get("role"));
  const [slug, setSlug] = useState(() => new URLSearchParams(location.search).get("role") ?? localStorage.getItem("yori.role") ?? undefined);
  useEffect(() => {
    if (slug && !isChildWindow.current) localStorage.setItem("yori.role", slug);
  }, [slug]);
  const [messages, setMessages] = useState<Message[]>([]);
  const [draft, setDraft] = useState("");
  /** 粘贴进来、等着随下一句发出去的图片（data URL） */
  const [pasted, setPasted] = useState<PastedImg[]>([]);
  const draftRef = useRef(draft);
  draftRef.current = draft;
  const pastedRef = useRef(pasted);
  pastedRef.current = pasted;
  const pasteNo = useRef(0);
  const pasteId = useRef(0);
  /** 每个角色各留一份没发出去的草稿（连同粘贴的图）：换角色时存下这边的，取出那边的 */
  const drafts = useRef<Record<string, { draft: string; pasted: PastedImg[] }>>({});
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
    setMentionIdx(0);
    setMentionDismissed(false);
    // 报错是上一个角色的，不带过来
    setError(undefined);
  }, [slug]);
  const [skills, setSkills] = useState<{ name: string; description: string }[]>([]);
  const [mentionIdx, setMentionIdx] = useState(0);
  const [mentionDismissed, setMentionDismissed] = useState(false);
  /** 正在执行「画这一段」的历史消息 id */
  const [drawingMsgId, setDrawingMsgId] = useState<number>();
  /** 当前正在流式回复的是否为 `@旁白` 通道（角色无感） */
  const [replyNarrator, setReplyNarrator] = useState(false);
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
  const [confirms, setConfirms] = useState<ConfirmItem[]>([]);
  /** 办事模型 0 工具拒答/未执行的失败任务卡片（按角色常驻对话流底部，等待用户决策或重试） */
  const [failedTasks, setFailedTasks] = useState<FailedItem[]>([]);
  const failedId = useRef(0);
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
  /** 角色资源版本号：只在关闭设置或重载角色列表时递增，避免打开设置时重复重载立绘与头像 */
  const [roleAssetVersion, setRoleAssetVersion] = useState(0);
  const prevSettings = useRef(settings);
  useEffect(() => {
    if (prevSettings.current && !settings) setRoleAssetVersion((v) => v + 1);
    prevSettings.current = settings;
  }, [settings]);
  /** 历史消息请求序号：切角色、新开一轮、主动开口或清空对话时递增，拦截晚回来的旧快照 */
  const historySeq = useRef(0);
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
  // 关掉设置或重载角色后重新读一遍：可能刚在角色编辑器里换过图
  const { sprites, skins, background } = useSprites(slug, skin, roleAssetVersion);
  // 会话列表折叠成只剩头像的一窄条，记在本地
  const [rail, setRailState] = useState(() => localStorage.getItem("yori.roster") === "rail");
  const setRail = (on: boolean) => {
    localStorage.setItem("yori.roster", on ? "rail" : "full");
    setRailState(on);
  };
  // 会话列表：每个角色的头像和最后一条消息。发完一轮、关掉设置后各刷新一次
  const avatars = useAvatars(roles, roleAssetVersion);
  const [previews, setPreviews] = useState<Record<string, Preview>>({});
  useEffect(() => {
    if (busy) return;
    let active = true;
    api.previews().then((list) => active && setPreviews(Object.fromEntries(list.map((p) => [p.role, p])))).catch(() => {});
    return () => {
      active = false;
    };
  }, [roles, busy, settings]);

  useEffect(() => () => {
    Object.values(timers.current).forEach((id) => clearTimeout(id));
    timers.current = {};
  }, []);

  /** 同名的定时器只留最后一个 */
  const later = useCallback((name: string, ms: number, fn: () => void) => {
    clearTimeout(timers.current[name]);
    timers.current[name] = window.setTimeout(fn, ms);
  }, []);
  const flash = useCallback((text: string) => {
    setToast({ text, on: true });
    later("toast", 1800, () => setToast((t) => ({ ...t, on: false })));
  }, [later]);

  // ---- 视线：-1..1 的方向直接写进 CSS 变量，不经过 React，鼠标移动时不重绘整棵树
  const look = useCallback((x: number, y: number) => {
    stage.current?.style.setProperty("--lx", x.toFixed(3));
    stage.current?.style.setProperty("--ly", y.toFixed(3));
  }, []);
  const lookAt = useCallback((px: number, py: number) => {
    const r = portrait.current?.getBoundingClientRect();
    if (!r?.width) return;
    const dx = px - (r.left + r.width / 2), dy = py - (r.top + r.height * 0.4);
    const d = Math.hypot(dx, dy) || 1, k = Math.min(1, d / 280);
    look((dx / d) * k, (dy / d) * k);
  }, [look]);

  const setMood = useCallback((m: Mood, backAfter?: number) => {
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
  }, [later, look, lookAt]);

  const setPrefs = useCallback((p: Prefs) => {
    setPrefsState(p);
    try {
      localStorage.setItem("yori-prefs", JSON.stringify(p));
    } catch {
      // 存不了就只在这次运行里生效
    }
  }, []);
  useEffect(() => {
    document.documentElement.style.setProperty("--red", prefs.accent);
  }, [prefs.accent]);

  const reloadRoles = useCallback(async () => {
    const list = await api.listRoles();
    setRoles(list);
    setRoleAssetVersion((v) => v + 1);
    // 当前角色被删掉了，就换到第一个
    setSlug((s) => (list.some((r) => r.slug === s) ? s : list[0]?.slug));
  }, []);
  useEffect(() => {
    reloadRoles().catch((e) => setError(String(e)));
  }, [reloadRoles]);
  useEffect(() => {
    if (!slug) return;
    let active = true;
    const seq = ++historySeq.current;
    setUnread((u) => u.filter((r) => r !== slug));
    // 连着点了几个角色时，晚回来的旧请求不能盖掉现在这个角色的消息
    api.history(slug)
      .then((m) => active && slugRef.current === slug && historySeq.current === seq && setMessages(m))
      .catch((e) => active && slugRef.current === slug && setError(String(e)));
    return () => {
      active = false;
    };
  }, [slug]);
  // 上下文的组成：换角色、消息有变化（包括标记「不像她」）、设置关掉之后都重新算。这个角色正在生成时不算；
  // 别的角色在生成时照算，不然换过来看到的还是那个角色的
  useEffect(() => {
    if (!slug || settings || (streaming !== null && replying === slug)) return;
    let active = true;
    api.contextUsage(slug).then((u) => active && slugRef.current === slug && setUsage(u)).catch(() => {});
    return () => {
      active = false;
    };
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
  useLayoutEffect(toBottom, [messages, streaming, error, activity, liveImages, confirms, failedTasks, plan, jobs, liveThinking]);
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

  // 后台任务：进行中挂进度条；画图完成/失败后原地回挂原消息并留一条可关闭的轻量提醒，不再插入新聊天；帮手任务做完仍由她转述
  useEffect(() => {
    let active = true;
    const patchMessage = (role: string, messageId: number) => {
      api.history(role).then((hist) => {
        if (!active || slugRef.current !== role) return;
        const updated = hist.find((x) => x.id === messageId);
        if (!updated) return;
        setMessages((cur) => cur.map((m) => (m.id === messageId ? updated : m)));
      }).catch(() => {});
    };
    const offJob = api.onBackground((job) => {
      if (!active) return;
      const on = job.state === "waiting" || job.state === "running";
      const keepDone = job.kind === "image" && (job.state === "done" || job.state === "failed");
      setJobs((l) => {
        const prev = l.find((j) => j.id === job.id);
        const since = prev && prev.state === "running" && job.state === "running" ? prev.since : Date.now();
        return [...l.filter((j) => j.id !== job.id), ...(on || keepDone ? [{ ...job, since }] : [])];
      });
      if (job.kind === "image" && !on) {
        setLibVersion((v) => v + 1);
        if (job.role === slugRef.current) {
          if (job.message_id) patchMessage(job.role, job.message_id);
        } else if (job.state !== "cancelled") {
          setUnread((u) => (u.includes(job.role) ? u : [...u, job.role]));
          const name = rolesRef.current.find((r) => r.slug === job.role)?.name ?? job.role;
          flash(`${name}的图${job.state === "done" ? "画好了" : "没画成"}：${job.title}`);
        }
        return;
      }
      // 帮手任务做完了提醒一声：结果随后会由她说出来；失败了也要让人知道；主动取消不打扰
      if (!on && job.state !== "cancelled") flash(`${jobLabel(job)}${job.state === "done" ? "做完了" : "没做成"}：${job.title}`);
    });
    const offConfirm = api.onConfirm(({ id, role, card }) => {
      if (!active) return;
      setConfirms((l) => (l.some((c) => c.id === id) ? l : [...l, { id, card, role, bg: true }]));
      if (role !== slugRef.current) {
        const name = rolesRef.current.find((r) => r.slug === role)?.name ?? role;
        flash(`${name}在等你确认，切回去看看`);
      }
    });
    const offResolved = api.onConfirmResolved((id) => active && setConfirms((l) => l.filter((c) => c.id !== id)));
    const offSuggested = api.onSuggested((s) => active && s.role === slugRef.current && setSuggestion({ after: s.after, text: s.text }));
    const offSpoke = api.onSpoke((role, message) => {
      if (!active) return;
      if (role !== slugRef.current) {
        setUnread((u) => (u.includes(role) ? u : [...u, role]));
        api.previews().then((list) => active && setPreviews(Object.fromEntries(list.map((p) => [p.role, p])))).catch(() => {});
        return;
      }
      ++historySeq.current;
      setMessages((m) => (m.some((x) => x.id === message.id) ? m : [...m, message]));
      setLibVersion((v) => v + 1);
      if (!busyRef.current) setMood("pleased", 1800);
    });
    return () => {
      active = false;
      void offJob.then((f) => f(), () => {});
      void offConfirm.then((f) => f(), () => {});
      void offResolved.then((f) => f(), () => {});
      void offSuggested.then((f) => f(), () => {});
      void offSpoke.then((f) => f(), () => {});
    };
  }, [flash, setMood]);
  // 任务清单：换角色、每一轮开始和结束时重新读（做完了的清单后端不再给）。晚回来的旧请求不盖掉现在这个角色的
  useEffect(() => {
    if (!slug) return;
    let active = true;
    api.plan(slug).then((p) => active && slugRef.current === slug && setPlan(p)).catch(() => {});
    return () => {
      active = false;
    };
  }, [slug, streaming === null]);

  // 回复之后判断出的情绪反映到立绘上
  useEffect(() => {
    let active = true;
    const off = api.onJudged((j) => {
      if (!active) return;
      // 用户已经在说下一句、她已经在想了，就不打断
      // 判定结果是发给所有窗口的：不是这个窗口里的回复就不动立绘
      if (!busyRef.current && j.mood !== "calm" && messagesRef.current.some((m) => m.id === j.id)) setMood(j.mood === "pleased" ? "pleased" : "poke", 2600);
    });
    return () => {
      active = false;
      void off.then((f) => f(), () => {});
    };
  }, [setMood]);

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

  // 全局快捷键与视线跟随只绑定一次，通过 ref 读取最新状态，pointermove 走 rAF 节流
  const globalRef = useRef({ zoom, settings, library, prefs, nextRole, newWindow });
  globalRef.current = { zoom, settings, library, prefs, nextRole, newWindow };
  useEffect(() => {
    let raf = 0;
    let lastX = 0;
    let lastY = 0;
    const onKey = (e: KeyboardEvent) => {
      const g = globalRef.current;
      const mod = e.metaKey || e.ctrlKey;
      const k = e.key.toLowerCase();
      if (e.key === "Escape" && g.zoom) setZoom(undefined);
      else if (e.key === "Escape" && g.settings) setSettings(false);
      else if (mod && k === ",") setSettings(!g.settings);
      else if (g.settings) return;
      else if (mod && k === "l") {
        // 侧栏收起时先展开
        setLibrary(!g.library || !g.prefs.portrait);
        if (!g.prefs.portrait) setPrefs({ ...g.prefs, portrait: true });
      }
      else if (mod && k === "\\") setPrefs({ ...g.prefs, portrait: !g.prefs.portrait });
      else if (mod && k === "k") g.nextRole();
      else if (mod && k === "n") g.newWindow();
      else return;
      e.preventDefault();
    };
    const onMove = (e: PointerEvent) => {
      const m = moodRef.current;
      if (!globalRef.current.prefs.gaze || (m !== "idle" && m !== "pleased" && m !== "poke")) return;
      lastX = e.clientX;
      lastY = e.clientY;
      if (raf) return;
      raf = window.requestAnimationFrame(() => {
        raf = 0;
        lookAt(lastX, lastY);
      });
    };
    const onLeave = () => {
      if (raf) {
        cancelAnimationFrame(raf);
        raf = 0;
      }
      look(0, 0);
    };
    window.addEventListener("keydown", onKey);
    window.addEventListener("pointermove", onMove);
    document.addEventListener("pointerleave", onLeave);
    return () => {
      if (raf) cancelAnimationFrame(raf);
      window.removeEventListener("keydown", onKey);
      window.removeEventListener("pointermove", onMove);
      document.removeEventListener("pointerleave", onLeave);
    };
  }, [look, lookAt, setPrefs]);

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
  // 输入以 @ 开头、还没打空格时，弹出快捷选择菜单（@旁白 置顶，其次当前角色）
  const mentionHints = useMemo(() => {
    if (mentionDismissed || !/^@[^\s]*$/.test(draft)) return [];
    const q = draft.slice(1).toLowerCase();
    const list: { handle: string; aliases: string[]; desc: string; narrator?: boolean }[] = [
      { handle: "旁白", aliases: ["旁白", "pb", "pangbai", "narrator", "dm", "导演"], desc: "直接指挥场外旁白（角色无感：画图、描写、查资料）", narrator: true },
    ];
    if (current) {
      list.push({
        handle: current.name,
        aliases: [current.name.toLowerCase(), current.slug.toLowerCase()],
        desc: `点名由${current.name}来做（角色感知）`,
      });
    }
    return list.filter((x) => !q || x.handle.toLowerCase().includes(q) || x.aliases.some((a) => a.includes(q)));
  }, [draft, mentionDismissed, current]);
  const activeMention = mentionHints.length ? Math.min(mentionIdx, mentionHints.length - 1) : 0;
  const isNarratorDraft = /^@旁白(?:\s|$)/.test(draft);
  const pickMention = (handle: string) => {
    setDraft(`@${handle} `);
    setMentionIdx(0);
    setMentionDismissed(false);
    input.current?.focus();
  };

  /** 粘贴板里有图片就收下，等着随下一句发出去。文字照常粘贴 */
  function onPaste(e: ClipboardEvent<HTMLTextAreaElement>) {
    const files = [...e.clipboardData.files].filter((f) => /^image\/(png|jpeg|webp)$/.test(f.type));
    if (!files.length) return;
    e.preventDefault();
    // 图片在框里只占一个「[图片 #n]」的位置，删掉这几个字就是不发这张
    let room = MAX_PASTED - pasted.filter((p) => draft.includes(imageTag(p.n))).length;
    for (const file of files) {
      if (file.size > MAX_IMAGE_BYTES) {
        flash("图片超过 10 MB，发不出去");
        continue;
      }
      if (room-- <= 0) {
        flash(`一次最多发 ${MAX_PASTED} 张图片`);
        break;
      }
      const id = ++pasteId.current;
      const n = ++pasteNo.current;
      const tag = imageTag(n);
      document.execCommand("insertText", false, tag);
      // 先占上位置（还没读完的 src 是空的），读完再填。读完时换了角色，就填进那个角色存着的草稿
      const owner = slug;
      setPasted((l) => [...l, { id, n, src: "" }]);
      const reader = new FileReader();
      reader.onload = () => {
        const fill = (l: PastedImg[]) => l.map((p) => (p.id === id && !p.src ? { ...p, src: String(reader.result) } : p));
        if (slugRef.current === owner) setPasted(fill);
        else if (owner && drafts.current[owner]) drafts.current[owner] = { ...drafts.current[owner], pasted: fill(drafts.current[owner].pasted) };
      };
      const dropBroken = () => {
        const drop = (l: PastedImg[]) => l.filter((p) => p.id !== id);
        if (slugRef.current === owner) {
          setPasted(drop);
          setDraft((d) => d.replace(tag, ""));
        } else if (owner && drafts.current[owner]) {
          drafts.current[owner] = {
            draft: drafts.current[owner].draft.replace(tag, ""),
            pasted: drop(drafts.current[owner].pasted),
          };
        }
        flash("读取粘贴的图片失败");
      };
      reader.onerror = dropBroken;
      reader.onabort = dropBroken;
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
    const rawText = kept.reduce((t, p) => t.replace(imageTag(p.n), ""), draft).trim();
    const images = kept.map((p) => p.src);
    if ((!rawText && !images.length) || !slug) return;
    let narrator = false;
    let text = rawText;
    if (/^@旁白(?:\s+|$)/.test(rawText)) {
      narrator = true;
      text = rawText.replace(/^@旁白\s*/, "").trim();
      if (!text && !images.length) {
        flash("请在 @旁白 后面写上想让旁白做的事");
        return;
      }
    } else if (current) {
      const escaped = current.name.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
      const re = new RegExp(`^@${escaped}(?:\\s+|$)`);
      if (re.test(rawText)) {
        text = rawText.replace(re, "").trim();
        if (!text && !images.length) return;
      }
    }
    stick.current = true;
    setDraft("");
    setPasted([]);
    pasteNo.current = 0;
    setMentionIdx(0);
    setMentionDismissed(false);
    setSuggestion(undefined);
    recall.current = undefined;
    setError(undefined);
    // 模型和思考开关按发出时的算
    setQueue((q) => [...q, { key: Date.now() + Math.random(), role: slug, text, images, model, think: canThink ? think : undefined, narrator }]);
  }

  // 空闲了就取队首的那条去跑。取出和标成忙在同一次渲染里，不会取两次
  useEffect(() => {
    if (busy || !queue.length) return;
    const [next, ...rest] = queue;
    setQueue(rest);
    void run(next);
  }, [busy, queue]);

  const modelRef = useRef<string>();
  modelRef.current = model;
  const modelsRef = useRef<{ name: string; thinking: boolean }[]>([]);
  modelsRef.current = models;

  /** 把一个失败任务放进对话流底部的决策/重试卡片区（同一消息同步骤不重复追加） */
  const pushFailedTask = useCallback(
    (
      role: string,
      task: FailedTask,
      opts: { preferredModel?: string; sourceMessageId?: number; stepIndex?: number; turnToken?: string; narrator?: boolean; anchorMessageId?: number } = {},
    ) => {
      const chosen = opts.preferredModel || modelRef.current || modelsRef.current[0]?.name || "";
      const stepIndex = opts.stepIndex ?? task.step_index ?? 0;
      setFailedTasks((l) => {
        if (
          opts.sourceMessageId !== undefined
            ? l.some((x) => x.sourceMessageId === opts.sourceMessageId && x.stepIndex === stepIndex)
            : l.some((x) => x.role === role && x.task === task.task && x.who === task.who && x.turnToken === opts.turnToken && x.anchorMessageId === opts.anchorMessageId)
        ) {
          return l;
        }
        return [
          ...l,
          {
            ...task,
            id: ++failedId.current,
            role,
            workerModel: chosen,
            sourceMessageId: opts.sourceMessageId,
            stepIndex,
            turnToken: opts.turnToken,
            narrator: opts.narrator,
            anchorMessageId: opts.anchorMessageId,
          },
        ];
      });
    },
    [],
  );

  /** 处理一轮回复或重试过程中的流式事件 */
  function makeStreamHandler(
    target: string,
    name: string,
    usedModel: string | undefined,
    turnToken: string,
    onTalking: () => void,
    opts: { narrator?: boolean; anchorMessageId?: number } = {},
  ) {
    const here = () => slugRef.current === target;
    return (ev: StreamEvent) => {
      if (ev.type === "delta") {
        onTalking();
        if (here() && !opts.narrator) setMood("talk");
        setStreaming((s) => (s ?? "") + ev.text);
      } else if (ev.type === "thinking") {
        setLiveThinking((t) => t + ev.text);
      } else if (ev.type === "tool") {
        setActivity(ev.status === "start" ? ev.name : undefined);
        if (ev.args && here() && !opts.narrator) {
          try {
            setPlan(String(JSON.parse(ev.args).steps ?? "").split("\n").map((l) => l.trim().replace(/^- /, "")).filter((l) => /^\[[ xX]\]/.test(l)));
          } catch {
            // 参数不是合法的 JSON 时后端已经报错给模型了，这里不用管
          }
        }
        if (ev.status === "start" && here() && !opts.narrator) setMood("think");
      } else if (ev.type === "image") {
        setLiveImages((l) => [...l, ev.b64]);
      } else if (ev.type === "confirm") {
        setConfirms((l) => [...l, { id: ev.id, card: ev.card, role: target }]);
        if (!here()) flash(`${name}在等你确认，切回去看看`);
      } else if (ev.type === "task_failed") {
        pushFailedTask(target, ev.task, {
          preferredModel: usedModel,
          stepIndex: ev.task.step_index ?? 0,
          turnToken,
          narrator: opts.narrator,
          anchorMessageId: opts.anchorMessageId,
        });
        if (!here()) flash(`${name}有任务没执行成功，切回去处理`);
      } else {
        // 本轮结束拿到真实 message.id 后，回填到本轮产生的失败卡片上，之后重试/直画/忽略才能同步改写该条历史状态
        const doneId = ev.message.id;
        setFailedTasks((l) => l.map((x) => (x.turnToken === turnToken ? { ...x, sourceMessageId: doneId, turnToken: undefined } : x)));
        if (here()) {
          ++historySeq.current;
          setMessages((m) => [...m, ev.message]);
          setSaid(`${opts.narrator ? "旁白" : name}：${ev.message.content}`);
        } else {
          setUnread((u) => (u.includes(target) ? u : [...u, target]));
          flash(`${opts.narrator ? "旁白" : name}回复了`);
        }
      }
    };
  }

  /** 刷新当前角色的历史消息（用于直画/重试回写数据库后同步历史条状态） */
  const refreshHistory = useCallback(async (target: string) => {
    if (slugRef.current !== target) return;
    const seq = ++historySeq.current;
    try {
      const hist = await api.history(target);
      if (slugRef.current === target && historySeq.current === seq) setMessages(hist);
    } catch {
      // 忽略刷新失败
    }
  }, []);

  async function run({ key, role: target, text, images, model: turnModel, think: turnThink, narrator }: Queued) {
    // 这一轮属于发出时的角色。中途换去看别的角色，下面的事件都只认它
    const here = () => slugRef.current === target;
    const name = rolesRef.current.find((r) => r.slug === target)?.name ?? target;
    setReplying(target);
    setReplyNarrator(!!narrator);
    turnKey.current = String(key);
    setStreaming("");
    setLiveThinking("");
    if (here()) {
      ++historySeq.current;
      if (!narrator) setMood("think");
      setMessages((m) => [
        ...m,
        {
          id: -Date.now(),
          sender: "user",
          content: text,
          in_context: !narrator,
          channel: narrator ? "narrator" : "role",
          created_at: Date.now() / 1000,
          tools: [],
          images,
          thinking: "",
          model: "",
          steps: "",
        },
      ]);
    }
    let talking = false;
    let failed = false;
    try {
      const handler = makeStreamHandler(target, name, turnModel, String(key), () => { talking = true; }, { narrator });
      if (narrator) {
        await api.sendNarrator(String(key), target, text, turnModel, images, turnThink, handler);
      } else {
        await api.send(String(key), target, text, turnModel, images, turnThink, handler);
      }
      // 一个字都没收到就被停止时，直接回到平静；旁白通道不动角色立绘情绪
      if (here() && !narrator) setMood(talking ? "pleased" : "idle", talking ? 1400 : undefined);
    } catch (e) {
      failed = true;
      if (here()) setError(String(e));
      else flash(`${narrator ? "旁白" : name}没回复成：${e}`);
      if (!narrator) setMood("idle");
    } finally {
      // 等库里的历史同步完再释放 busy，避免队列下一轮的乐观消息被旧 history 快照冲掉
      if (here()) {
        const seq = ++historySeq.current;
        try {
          const hist = await api.history(target);
          if (slugRef.current === target && historySeq.current === seq) setMessages(hist);
        } catch {
          // 忽略同步失败，保留当前视图
        }
      }
      // 发送失败且尚未收到回复时，若输入框为空则恢复草稿与图片，避免用户输入丢失
      if (failed && !talking && here() && !draftRef.current && pastedRef.current.length === 0) {
        const restored = images.map((src, idx) => ({ id: ++pasteId.current, n: idx + 1, src }));
        pasteNo.current = restored.length;
        const prefix = restored.map((p) => imageTag(p.n)).join("");
        const body = prefix ? (text ? `${prefix} ${text}` : prefix) : text;
        setPasted(restored);
        setDraft(narrator ? `@旁白 ${body}` : body);
      }
      turnKey.current = undefined;
      setStreaming(null);
      setReplying(undefined);
      setReplyNarrator(false);
      setActivity(undefined);
      setLiveImages([]);
      setLiveThinking("");
      // 后台任务的卡片不随这一轮结束清掉，留到用户点为止
      setConfirms((l) => l.filter((c) => c.bg));
      setLibVersion((v) => v + 1);
    }
  }

  /** 用用户编辑后的任务说明和临时选定的办事模型重试一次（不修改 config.yaml） */
  async function retryFailed(item: FailedItem) {
    if (busy || !item.task.trim()) return;
    const target = item.role;
    const here = () => slugRef.current === target;
    const name = rolesRef.current.find((r) => r.slug === target)?.name ?? target;
    const key = `retry-${Date.now()}-${Math.random()}`;
    const chosenWorker = item.workerModel || model;
    setFailedTasks((l) => l.filter((x) => x.id !== item.id));
    setError(undefined);
    stick.current = true;
    setReplying(target);
    setReplyNarrator(!!item.narrator);
    turnKey.current = key;
    setStreaming("");
    setLiveThinking("");
    if (here() && !item.narrator) setMood("think");
    let talking = false;
    try {
      const payload: FailedTask = { task: item.task.trim(), who: item.who, reason: item.reason, her: item.her, private: item.private, refs: item.refs };
      await api.retryTask(
        key,
        target,
        payload,
        chosenWorker,
        model,
        canThink ? think : undefined,
        makeStreamHandler(target, name, chosenWorker, key, () => { talking = true; }, { narrator: item.narrator, anchorMessageId: item.anchorMessageId }),
        { messageId: item.sourceMessageId, stepIndex: item.stepIndex, narrator: item.narrator, anchorMessageId: item.anchorMessageId },
      );
      if (here() && !item.narrator) setMood(talking ? "pleased" : "idle", talking ? 1400 : undefined);
    } catch (e) {
      // 传输/配置报错时把卡片还给用户，保留编辑过的任务说明
      setFailedTasks((l) => [...l, item]);
      if (here()) setError(String(e));
      else flash(`${name}重试失败：${e}`);
      if (!item.narrator) setMood("idle");
    } finally {
      if (here()) {
        const seq = ++historySeq.current;
        try {
          const hist = await api.history(target);
          if (slugRef.current === target && historySeq.current === seq) setMessages(hist);
        } catch {
          // 忽略同步失败
        }
      }
      turnKey.current = undefined;
      setStreaming(null);
      setReplying(undefined);
      setReplyNarrator(false);
      setActivity(undefined);
      setLiveImages([]);
      setLiveThinking("");
      setConfirms((l) => l.filter((c) => c.bg));
      setLibVersion((v) => v + 1);
    }
  }

  /** 跳过拒答的办事模型，直接把任务说明送入带确认卡片的后台画图流程，并把原历史步骤标为已处理 */
  async function drawDirectly(item: FailedItem) {
    if (!item.task.trim()) return;
    try {
      stick.current = true;
      await api.queueImageTask(item.role, item.task.trim(), {
        withMe: item.her,
        model,
        sourceMessageId: item.anchorMessageId ?? item.sourceMessageId,
        sourceStepIndex: item.sourceMessageId !== undefined ? item.stepIndex : undefined,
      });
      setFailedTasks((l) => l.filter((x) => x.id !== item.id));
      if (item.sourceMessageId !== undefined) await refreshHistory(item.role);
    } catch (e) {
      flash(String(e));
    }
  }

  /** 「画这一段」：由旁白读取截至该条消息的场景并直接发出锚定到该消息的画图确认卡片（角色无感、不新增聊天消息） */
  const drawMessageScene = useCallback(async (messageId: number) => {
    const target = slugRef.current;
    if (!target || busyRef.current) return;
    const key = `draw-${Date.now()}-${Math.random()}`;
    const usedModel = modelRef.current;
    setDrawingMsgId(messageId);
    try {
      await api.drawMessage(key, target, messageId, usedModel, (ev) => {
        if (ev.type === "task_failed") {
          stick.current = true;
          pushFailedTask(target, ev.task, {
            preferredModel: usedModel,
            stepIndex: ev.task.step_index ?? 0,
            turnToken: key,
            narrator: true,
            anchorMessageId: messageId,
          });
        }
      });
    } catch (e) {
      flash(String(e));
    } finally {
      setDrawingMsgId((cur) => (cur === messageId ? undefined : cur));
    }
  }, [flash, pushFailedTask]);

  /** 在画图确认卡片内按用户补充要求，让模型进一步完善英文提示词并同步中文说明 */
  async function refineCard(id: number) {
    const item = confirms.find((c) => c.id === id);
    if (!item || item.refining || item.decision) return;
    const instruction = (item.refineText ?? "").trim();
    if (!instruction) return;
    const targetRole = item.role ?? slugRef.current;
    if (!targetRole) return;
    const currentPrompt = item.edit?.prompt ?? item.card.lines[0]?.[1] ?? "";
    const zhLine = item.card.lines.find(([k]) => k === "中文")?.[1] ?? "";
    const currentZh = item.edit?.prompt_zh ?? zhLine;
    const chosenModel = item.refineModel ?? modelRef.current;
    setConfirms((l) => l.map((c) => (c.id === id ? { ...c, refining: true, refineErr: undefined } : c)));
    try {
      const res = await api.refineImagePrompt(targetRole, currentPrompt, currentZh, instruction, chosenModel);
      setConfirms((l) =>
        l.map((c) =>
          c.id === id
            ? {
                ...c,
                refining: false,
                refineText: "",
                refineErr: undefined,
                edit: { ...c.edit, prompt: res.prompt, prompt_zh: res.prompt_zh || undefined },
              }
            : c,
        ),
      );
    } catch (e) {
      setConfirms((l) => l.map((c) => (c.id === id ? { ...c, refining: false, refineErr: String(e) } : c)));
    }
  }

  /** 忽略失败卡片，并同步把原历史步骤标为「已忽略」 */
  function dismissFailed(item: FailedItem) {
    setFailedTasks((l) => l.filter((x) => x.id !== item.id));
    if (item.sourceMessageId === undefined) return;
    const mid = item.sourceMessageId;
    api.resolveFailedStep(mid, item.stepIndex, "已忽略").then((updated) => {
      if (updated) setMessages((all) => all.map((m) => (m.id === mid ? { ...m, steps: updated } : m)));
    }).catch(() => {});
  }

  /** 对历史消息里被拒/未执行的步骤打开决策卡片 */
  const openFailedFromHistory = useCallback((messageId: number, fs: ParsedFailedStep, narrator?: boolean) => {
    const role = slugRef.current;
    if (!role) return;
    stick.current = true;
    pushFailedTask(role, fs, { sourceMessageId: messageId, stepIndex: fs.stepIndex, narrator });
  }, [pushFailedTask]);

  /** 对历史消息里失败的 generate_image 记录一键重新发起画图确认，并更新该条历史状态 */
  const retryFailedImage = useCallback((messageId: number, toolIndex: number, t: ToolRecord) => {
    const role = slugRef.current;
    if (!role) return;
    let prompt = "";
    let promptZh = "";
    let size: string | undefined;
    let resolution: string | undefined;
    let withMe = false;
    let useAttached = false;
    try {
      const a = JSON.parse(t.args || "{}");
      prompt = String(a.prompt ?? "");
      promptZh = String(a.prompt_zh ?? "");
      if (typeof a.size === "string" && a.size) size = a.size;
      if (typeof a.resolution === "string" && a.resolution) resolution = a.resolution;
      withMe = Boolean(a.with_me);
      useAttached = Boolean(a.use_attached);
    } catch {
      // 忽略畸形参数
    }
    if (!prompt.trim()) {
      flash("这条画图记录里没有可用的提示词");
      return;
    }
    stick.current = true;
    api
      .queueImageTask(role, prompt, {
        promptZh,
        size,
        resolution,
        withMe,
        useAttached,
        model: modelRef.current,
        sourceMessageId: messageId,
        sourceToolIndex: toolIndex,
      })
      .then(() => refreshHistory(role))
      .catch((e) => flash(String(e)));
  }, [flash, refreshHistory]);

  function decide(id: number, decision: Decision) {
    // 卡片上改过的内容（画图的提示词）随确认一起送回
    const edit = decision === "deny" ? undefined : confirms.find((c) => c.id === id)?.edit;
    setConfirms((l) => l.map((c) => (c.id === id ? { ...c, decision } : c)));
    api.resolveConfirm(id, decision, edit).catch((e) => flash(String(e)));
  }

  /** 「不像她」/「同步进剧情」：切换消息是否进入角色上下文 */
  const toggleContext = useCallback(async (m: Message) => {
    try {
      await api.setInContext(m.id, !m.in_context);
      setMessages((all) => all.map((x) => (x.id === m.id ? { ...x, in_context: !m.in_context } : x)));
      if (m.channel !== "narrator" && m.in_context) setMood("poke", 1900);
    } catch (e) {
      flash(String(e));
    }
  }, [flash, setMood]);

  const closeSettings = useCallback(() => setSettings(false), []);
  const handleReset = useCallback(() => {
    ++historySeq.current;
    setMessages([]);
    setPlan([]);
    setSuggestion(undefined);
    setFailedTasks((l) => l.filter((x) => x.role !== slugRef.current));
    setJobs((l) => l.filter((j) => j.role !== slugRef.current || j.state === "waiting" || j.state === "running"));
    setLibVersion((v) => v + 1);
  }, []);
  const handleJump = useCallback((id: number) => {
    stick.current = false;
    const el = document.getElementById(`m${id}`);
    el?.scrollIntoView({ block: "center", behavior: "smooth" });
    el?.classList.remove("found");
    void el?.offsetWidth;
    el?.classList.add("found");
  }, []);

  // 以前发过的话，最近的在前，连着重复的只留一条；旁白指令自动带 @旁白 前缀
  const sent = useMemo(
    () =>
      messages
        .filter((m) => m.sender === "user" && m.content)
        .map((m) => (m.channel === "narrator" ? `@旁白 ${m.content}` : m.content))
        .reverse()
        .filter((c, i, all) => c !== all[i - 1]),
    [messages],
  );
  const lastReply = useMemo(() => {
    for (let i = messages.length - 1; i >= 0; i--) {
      if (messages[i].sender === "assistant" && messages[i].channel !== "narrator") return messages[i].id;
    }
    return undefined;
  }, [messages]);
  // 锚定到具体历史消息的进行中后台画图（如「画这一段」或「跳过模型直画」）
  const pendingDrawByMsg = useMemo(() => {
    const map = new Map<number, "waiting" | "running">();
    for (const j of jobs) {
      if (j.role === slug && j.kind === "image" && j.message_id != null && (j.state === "waiting" || j.state === "running")) {
        map.set(j.message_id, j.state);
      }
    }
    return map;
  }, [jobs, slug]);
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
              // 当前角色用界面上的非旁白消息，比后端的预览新
              const last = on && messages.length ? ([...messages].reverse().find((m) => m.channel !== "narrator") ?? previews[r.slug]) : previews[r.slug];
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
              onJump={handleJump}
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
                  const target = slug;
                  if (!target) return;
                  setCompacting(true);
                  try {
                    const n = await api.compact(target);
                    flash(n ? `压缩了 ${n} 条，之后靠摘要` : "没有可以压缩的");
                    const u = await api.contextUsage(target);
                    if (slugRef.current === target) setUsage(u);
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
              <MessageItem
                key={m.id}
                m={m}
                showDay={i === 0 || day(messages[i - 1].created_at) !== day(m.created_at)}
                isLast={m.id === lastReply}
                roleName={current?.name ?? "她"}
                busy={busy}
                drawing={drawingMsgId === m.id}
                drawDisabled={busy || drawingMsgId !== undefined}
                pendingDraw={pendingDrawByMsg.get(m.id)}
                foldImages={prefs.foldImages}
                onZoom={setZoom}
                onToggleContext={toggleContext}
                onOpenFailed={openFailedFromHistory}
                onRetryImage={retryFailedImage}
                onDrawMessage={drawMessageScene}
              />
            ))}
            {live && liveThinking && <Thought text={liveThinking} live />}
            {live && streaming && (
              replyNarrator ? (
                <div className="turn narr-turn">
                  <div className="narr-tag"><i aria-hidden="true" />旁白 · {current?.name ?? "角色"}无感</div>
                  <Reply text={stripNarratorTag(streaming)} />
                </div>
              ) : (
                <Reply text={streaming} />
              )
            )}
            {/* 这一轮没结束就一直亮着：模型在写工具参数、在两段话之间停顿时都没有别的东西可看。工具在跑时有它自己的进度行；只受本轮阻塞卡片影响 */}
            {live && !activity && !confirms.some((c) => !c.decision && !c.bg) && (
              <div className={replyNarrator ? "msg her typing narr-typing" : "msg her typing"} role="status" aria-label={replyNarrator ? "旁白正在处理" : `${current?.name ?? "她"}正在回复`}><i /><i /><i /></div>
            )}
            {live && liveImages.map((b64, i) => <Fold key={i} on={prefs.foldImages}><span className="msg-img"><img src={`data:image/png;base64,${b64}`} alt="生成的图片" /></span></Fold>)}
            {queue.filter((q) => q.role === slug).map((q) => (
              <div className="queued" key={q.key}>
                <div className={q.narrator ? "msg me to-narr" : "msg me"}>
                  {q.narrator && <span className="to-tag">@旁白</span>}
                  {q.text}{q.images.length > 0 && `${q.text ? " " : ""}[图片×${q.images.length}]`}
                </div>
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
            {confirms.filter((c) => !c.decision && (c.bg ? c.role === slug : live)).map(({ id, card, decision, edit, refineText, refineModel, refining, refineErr }) => {
              const hasZhLine = card.lines.some(([k]) => k === "中文");
              return (
              <section className="card" key={id} aria-label={`系统：${card.title}前确认`}>
                <header><span>SYSTEM</span><span>{card.risk === "external" ? "每次都要确认" : "执行前确认"}</span></header>
                <strong>{card.title}</strong>
                {card.lines.map(([label, value], n) =>
                  card.editable && n === 0 ? (
                    <Fragment key={label}>
                      <label className="card-edit">
                        <b>{label}</b>
                        <textarea
                          rows={5}
                          spellCheck={false}
                          disabled={!!decision || !!refining}
                          value={edit?.prompt ?? value}
                          onChange={(e) => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, edit: { ...c.edit, prompt: e.target.value, prompt_zh: undefined } } : c)))}
                        />
                      </label>
                      <div className="card-refine">
                        <b>AI 补充</b>
                        <div className="refine-col">
                          <div className="refine-row">
                            <input
                              type="text"
                              placeholder="想加什么细节、构图、光线或衣着？回车或点「补充」让模型完善"
                              disabled={!!decision || !!refining}
                              value={refineText ?? ""}
                              onChange={(e) => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, refineText: e.target.value, refineErr: undefined } : c)))}
                              onKeyDown={(e) => {
                                if (e.key === "Enter" && !e.nativeEvent.isComposing && e.keyCode !== 229) {
                                  e.preventDefault();
                                  void refineCard(id);
                                }
                              }}
                            />
                            {models.length > 1 && (
                              <select
                                className="model-pick"
                                aria-label="用于补充提示词的模型"
                                disabled={!!decision || !!refining}
                                value={refineModel ?? model ?? ""}
                                onChange={(e) => setConfirms((l) => l.map((c) => (c.id === id ? { ...c, refineModel: e.target.value } : c)))}
                              >
                                {models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
                              </select>
                            )}
                            <button
                              type="button"
                              className="refine-go"
                              disabled={!!decision || !!refining || !(refineText ?? "").trim()}
                              onClick={() => void refineCard(id)}
                            >
                              {refining ? "补充中…" : "补充"}
                            </button>
                          </div>
                          {refineErr && <small className="refine-err">{refineErr}</small>}
                        </div>
                      </div>
                      {!hasZhLine && edit?.prompt_zh && (
                        <p><b>中文</b><span>{edit.prompt_zh}</span></p>
                      )}
                    </Fragment>
                  ) : (
                    <p key={label}>
                      <b>{label}</b>
                      <span>
                        {card.editable && label === "中文" && edit?.prompt_zh ? edit.prompt_zh : value}
                        {card.editable && label === "中文" && edit?.prompt !== undefined && edit.prompt !== card.lines[0][1] && !edit.prompt_zh && (
                          <small className="card-note">英文改过了，这段中文只是原来的意思</small>
                        )}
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
                    <button disabled={!!decision || !!refining} onClick={() => decide(id, "always")}>{decision === "always" ? "已确认，以后不再问" : "以后不再问"}</button>
                  )}
                  <button data-confirm="" disabled={!!decision || !!refining} onClick={() => decide(id, "approve")}>{decision === "approve" ? "已确认" : "确认"}</button>
                </div>
              </section>
              );
            })}
            {/* 办事模型 0 工具拒答/未执行的失败决策卡片：固定留在本角色对话流底部，支持改写任务、仅本次换模型重试或跳过模型直接画图 */}
            {failedTasks.filter((f) => f.role === slug).map((f) => {
              const imageTask = isImageTask(f);
              return (
                <section className="card card-fail" key={`fail-${f.id}`} aria-label="系统：任务未执行，请决策是否重试">
                  <header><span>SYSTEM</span><span className="fail-badge">任务未执行 · 0 次工具</span></header>
                  <strong>办事模型没有执行这次任务</strong>
                  <p><b>模型</b><span>{f.who}</span></p>
                  <p className="fail-reason"><b>原因</b><span>{f.reason}</span></p>
                  <label className="card-edit">
                    <b>任务说明</b>
                    <textarea
                      rows={4}
                      spellCheck={false}
                      value={f.task}
                      onChange={(e) => setFailedTasks((l) => l.map((x) => (x.id === f.id ? { ...x, task: e.target.value } : x)))}
                    />
                  </label>
                  {models.length > 0 && (
                    <div className="card-sizes">
                      <b>重试模型</b>
                      <div className="fail-model">
                        <select
                          className="model-pick"
                          aria-label="本次重试使用的模型"
                          value={f.workerModel}
                          onChange={(e) => setFailedTasks((l) => l.map((x) => (x.id === f.id ? { ...x, workerModel: e.target.value } : x)))}
                        >
                          {models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
                        </select>
                        <small className="card-note">仅本次重试使用，不改设置里的默认模型</small>
                      </div>
                    </div>
                  )}
                  {imageTask && (
                    <label className="card-check">
                      <b>参考图</b>
                      <span>
                        <input
                          type="checkbox"
                          checked={f.her}
                          onChange={(e) => setFailedTasks((l) => l.map((x) => (x.id === f.id ? { ...x, her: e.target.checked } : x)))}
                        />
                        附带角色参考图（若生图模型支持）
                      </span>
                    </label>
                  )}
                  <div className="acts">
                    <button type="button" onClick={() => dismissFailed(f)}>忽略</button>
                    {imageTask && (
                      <button type="button" disabled={!f.task.trim()} onClick={() => void drawDirectly(f)}>跳过模型直接画图</button>
                    )}
                    <button type="button" data-confirm="" disabled={busy || !f.task.trim()} onClick={() => void retryFailed(f)}>重试任务</button>
                  </div>
                </section>
              );
            })}
            {error && <div className="err-line">{error}</div>}
            </div>
          </div>

          {mentionHints.length > 0 && (
            <ul className="skill-hints mention-hints" role="listbox" aria-label="点名对象">
              {mentionHints.map((m, idx) => (
                <li key={m.handle} className={idx === activeMention ? "active" : undefined}>
                  <button type="button" role="option" aria-selected={idx === activeMention} onMouseEnter={() => setMentionIdx(idx)} onClick={() => pickMention(m.handle)}>
                    <b>@{m.handle}</b><span>{m.desc}</span>
                  </button>
                </li>
              ))}
            </ul>
          )}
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
          {/* 这个角色后台正在做的事 & 刚画完的轻量提醒：固定在输入框上方，不打断对话。各角色各看各的 */}
          {jobs.some((j) => j.role === slug) && (
            <ul className="jobs" role="status" aria-label="后台任务">
              {jobs.filter((j) => j.role === slug).map((j) => (
                <li key={j.id}>
                  {j.state === "done" || j.state === "failed" ? (
                    <div className={`job-done ${j.state}`}>
                      <i aria-hidden="true" />
                      <b>{j.state === "done" ? "画好了" : "没画成"}</b>
                      <span title={j.error || j.title}>{j.state === "done" ? j.title : (j.error || j.title)}</span>
                      {j.state === "done" && j.image && (
                        <button type="button" onClick={() => setZoom(j.image!)}>看大图</button>
                      )}
                      {j.message_id != null && (
                        <button
                          type="button"
                          onClick={() => {
                            handleJump(j.message_id!);
                            setJobs((l) => l.filter((x) => x.id !== j.id));
                          }}
                        >
                          {j.state === "done" ? "跳到原对话" : "去重试"}
                        </button>
                      )}
                      <button
                        type="button"
                        className="job-x"
                        aria-label="关闭提醒"
                        title="关闭提醒"
                        onClick={() => setJobs((l) => l.filter((x) => x.id !== j.id))}
                      >
                        ×
                      </button>
                    </div>
                  ) : (
                    <details>
                      <summary title="点开看全部参数">
                        <i aria-hidden="true" />
                        <b>{jobLabel(j)}{j.state === "waiting" ? "等你确认" : `正在${j.kind === "image" ? "画" : "办"}`}</b>
                        <span>{j.title}</span>
                        {j.state !== "waiting" && <Elapsed since={j.since} />}
                      </summary>
                      <pre>{j.detail}</pre>
                    </details>
                  )}
                </li>
              ))}
            </ul>
          )}
          <form id="composer" className={isNarratorDraft ? "narr-mode" : undefined} onSubmit={send}>
            <button
              type="button"
              className={isNarratorDraft ? "to-pill narr" : "to-pill"}
              title={isNarratorDraft ? `发给旁白（${current?.name ?? "角色"}无感），点击切回对${current?.name ?? "她"}说` : "点击一键切到 @旁白（角色无感），或在框内输入 @ 快速选择"}
              onClick={() => {
                setMentionIdx(0);
                setMentionDismissed(false);
                setDraft((d) => (/^@旁白(?:\s|$)/.test(d) ? d.replace(/^@旁白\s*/, "") : `@旁白 ${d.replace(/^@\S+\s*/, "")}`));
                input.current?.focus();
              }}
            >
              {isNarratorDraft ? "TO 旁白" : `TO ${title}`}
            </button>
            <textarea
              id="input"
              ref={input}
              autoFocus
              autoComplete="off"
              rows={1}
              value={draft}
              placeholder={
                isNarratorDraft
                  ? "对旁白下指令（角色无感：画图、描写、查资料…）"
                  : hint
                    ? `${hint}　　⇥ Tab`
                    : current
                      ? `对${current.name}说点什么（输入 @ 可点名旁白）`
                      : ""
              }
              onPaste={onPaste}
              onKeyDown={(e) => {
                // @ 快捷选择菜单开启时，↑↓ 选人、Tab/Enter 补全、Esc 收起
                if (mentionHints.length > 0) {
                  if (e.key === "ArrowDown") {
                    e.preventDefault();
                    setMentionIdx((i) => (i + 1) % mentionHints.length);
                    return;
                  }
                  if (e.key === "ArrowUp") {
                    e.preventDefault();
                    setMentionIdx((i) => (i - 1 + mentionHints.length) % mentionHints.length);
                    return;
                  }
                  if (e.key === "Escape") {
                    e.preventDefault();
                    setMentionDismissed(true);
                    return;
                  }
                  if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing && e.keyCode !== 229)) {
                    e.preventDefault();
                    pickMention(mentionHints[activeMention].handle);
                    return;
                  }
                }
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
                const next = e.target.value;
                setDraft(next);
                setMentionIdx(0);
                setMentionDismissed(false);
                // 刚打出 / 时取一次技能列表：技能是磁盘上的文件，随时可能增减
                if (next === "/") api.listSkills().then(setSkills).catch(() => {});
                if (busy || /^@旁白(?:\s|$)/.test(next)) return;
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
        onClose={closeSettings}
        prefs={prefs}
        setPrefs={setPrefs}
        roles={roles}
        slug={slug}
        busy={busy}
        replying={replying}
        onSwitch={setSlug}
        onReset={handleReset}
        reloadRoles={reloadRoles}
        toast={flash}
      />
      <div id="toast" role="status" className={toast.on ? "on" : ""}><i />{toast.text}</div>
    </>
  );
}

/** 单条历史消息，memo 化避免输入草稿或流式输出时整列重渲染（含 KaTeX）。 */
const MessageItem = memo(function MessageItem({
  m, showDay, isLast, roleName, busy, drawing, drawDisabled, pendingDraw, foldImages, onZoom, onToggleContext, onOpenFailed, onRetryImage, onDrawMessage,
}: {
  m: Message;
  showDay: boolean;
  isLast: boolean;
  roleName: string;
  busy: boolean;
  drawing: boolean;
  drawDisabled: boolean;
  pendingDraw?: "waiting" | "running";
  foldImages?: boolean;
  onZoom: (path: string) => void;
  onToggleContext: (m: Message) => void;
  onOpenFailed: (messageId: number, fs: ParsedFailedStep, narrator?: boolean) => void;
  onRetryImage: (messageId: number, toolIndex: number, t: ToolRecord) => void;
  onDrawMessage: (messageId: number) => void;
}) {
  const failedSteps = useMemo(() => (m.sender === "assistant" ? parseFailedSteps(m.steps) : []), [m.sender, m.steps]);
  const isNarrator = m.channel === "narrator";
  return (
    <Fragment>
      {showDay && <div className="day">{day(m.created_at)}</div>}
      {m.sender === "user" ? (
        <>
          {m.images.length > 0 && (
            <div id={`m${m.id}`} className="sent-imgs">
              {m.images.map((p, idx) => <ToolImage key={`${m.id}-${idx}`} path={p} onZoom={onZoom} fold={foldImages} />)}
            </div>
          )}
          {m.content && (
            <div className={isNarrator ? "msg me to-narr" : "msg me"}>
              {isNarrator && <span className="to-tag">@旁白</span>}
              {m.content}
            </div>
          )}
        </>
      ) : (
        <div
          className={[
            "turn",
            isLast ? "last" : "",
            isNarrator ? "narr-turn" : "",
            isNarrator && m.in_context ? "synced" : "",
            drawing ? "drawing" : "",
          ].filter(Boolean).join(" ")}
          title={m.model ? `模型：${m.model}` : undefined}
        >
          {isNarrator && (
            <div className="narr-tag">
              <i aria-hidden="true" />
              旁白 · {m.in_context ? `已同步给${roleName}` : `${roleName}无感`}
            </div>
          )}
          {m.thinking && <Thought text={m.thinking} />}
          <Reply text={isNarrator ? stripNarratorTag(m.content) : m.content} id={`m${m.id}`} out={!isNarrator && !m.in_context} />
          {failedSteps.map((fs) =>
            fs.resolved ? (
              <div key={fs.stepIndex} className="fail-strip resolved" role="status">
                <i aria-hidden="true" />
                <span><b>{fs.resolved}</b>（原 {fs.who} 未执行）</span>
                <button type="button" onClick={() => onOpenFailed(m.id, fs, isNarrator)}>再次重试</button>
              </div>
            ) : (
              <div key={fs.stepIndex} className="fail-strip" role="status">
                <i aria-hidden="true" />
                <span><b>任务未执行</b>（{fs.who} · 0 次工具）：{fs.reason.length > 140 ? `${fs.reason.slice(0, 140)}…` : fs.reason}</span>
                <button type="button" onClick={() => onOpenFailed(m.id, fs, isNarrator)}>查看并重试</button>
              </div>
            ),
          )}
          <Tools messageId={m.id} tools={m.tools} onZoom={onZoom} fold={foldImages} onRetryImage={onRetryImage} />
          {pendingDraw && (
            <div className="img-pending" role="status">
              <i aria-hidden="true" />
              <span>{pendingDraw === "waiting" ? "已发画图确认卡片，确认后图片会显示在这里" : "后台画图中，完成后会直接显示在这里…"}</span>
            </div>
          )}
          {m.steps && <Thought text={m.steps} label="编排过程" />}
          <div className="turn-acts">
            {!isNarrator && (
              <button type="button" className="unlike act-draw" disabled={drawDisabled} onClick={() => onDrawMessage(m.id)}>
                {drawing ? "构思画面中…" : "画这一段"}
              </button>
            )}
            <button type="button" className="unlike" disabled={busy} onClick={() => onToggleContext(m)}>
              {isNarrator
                ? m.in_context
                  ? "已同步进剧情 · 撤销"
                  : "同步进剧情"
                : m.in_context
                  ? `这句不像${roleName}`
                  : "已标记，不再发给模型 · 撤销"}
            </button>
          </div>
        </div>
      )}
    </Fragment>
  );
});

/** 后台任务计时叶组件：独立每秒刷新，避免触发顶层 App 整树重渲染。 */
function Elapsed({ since }: { since: number }) {
  const [sec, setSec] = useState(() => Math.max(0, Math.floor((Date.now() - since) / 1000)));
  useEffect(() => {
    setSec(Math.max(0, Math.floor((Date.now() - since) / 1000)));
    const t = window.setInterval(() => setSec(Math.max(0, Math.floor((Date.now() - since) / 1000))), 1000);
    return () => clearInterval(t);
  }, [since]);
  return <time>{Math.floor(sec / 60)}:{String(sec % 60).padStart(2, "0")}</time>;
}

const CONTEXT_COLORS = ["var(--ink)", "#C7791A", "#1F3FE0", "#0A7D4B", "#B5179E", "#9A9A94", "var(--red)"];
const tokens = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));

/** 侧栏里的上下文组成：下一次发给模型的内容由哪几部分构成、各占多少。 */
function Context({ usage, busy, onCompact }: { usage: ContextUsage; busy: boolean; onCompact: () => void }) {
  const total = usage.parts.reduce((n, p) => n + p[1], 0) || 1;
  const limit = Math.max(1, usage.limit);
  const lastPart = usage.parts[usage.parts.length - 1];
  const history = lastPart ? lastPart[1] : 0;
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
      <div className="usage" role="img" aria-label={`用了上限的 ${Math.round((total / limit) * 100)}%。${usage.parts.map(([name, n]) => `${name} ${pct(n)}`).join("，")}`}>
        {usage.parts.map(([name, n], i) => n > 0 && <i key={name} style={{ flexGrow: n, background: CONTEXT_COLORS[i % CONTEXT_COLORS.length] }} />)}
        {total < limit && <i style={{ flexGrow: limit - total, background: "none" }} />}
      </div>
      <ul>
        {usage.parts.map(([name, n], i) => (
          <li key={name}>
            <i style={{ background: CONTEXT_COLORS[i % CONTEXT_COLORS.length] }} />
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

/** 一条回复下面：生成的图片、显式暴露的工具失败条，和默认收起的工具调用记录。 */
function Tools({
  messageId, tools, onZoom, fold, onRetryImage,
}: {
  messageId: number;
  tools: ToolRecord[];
  onZoom: (path: string) => void;
  fold?: boolean;
  onRetryImage: (messageId: number, toolIndex: number, t: ToolRecord) => void;
}) {
  if (!tools.length) return null;
  const errors = tools.map((t, idx) => ({ t, idx })).filter(({ t }) => t.status === "error");
  const pendingImages = tools.filter(
    (t) =>
      t.name === "generate_image" &&
      !t.image &&
      t.status === "ok" &&
      !t.result.includes("[Finished later:") &&
      (t.result.startsWith("Sent to the user for confirmation") || t.result.startsWith("Started in the background")),
  );
  return (
    <>
      {tools.map((t, i) => t.image && <ToolImage key={i} path={t.image} onZoom={onZoom} fold={fold} />)}
      {pendingImages.map((t, i) => (
        <div key={`pending-${i}`} className="img-pending" role="status">
          <i aria-hidden="true" />
          <span>{t.result.startsWith("Sent to") ? "已发画图确认卡片，确认后图片会显示在这里" : "后台画图中，完成后会直接显示在这里…"}</span>
        </div>
      ))}
      {errors.map(({ t, idx }) => {
        const { body, resolved } = splitResolvedFooter(t.result);
        return resolved ? (
          <div key={`err-${idx}`} className="fail-strip resolved" role="status">
            <i aria-hidden="true" />
            <span><b>{resolved}</b>（原{toolName(t.name)}失败：{body.length > 100 ? `${body.slice(0, 100)}…` : body}）</span>
            {t.name === "generate_image" && <button type="button" onClick={() => onRetryImage(messageId, idx, t)}>再次画图</button>}
          </div>
        ) : (
          <div key={`err-${idx}`} className="fail-strip" role="status">
            <i aria-hidden="true" />
            <span><b>{toolName(t.name)}失败</b>：{body.length > 160 ? `${body.slice(0, 160)}…` : body}</span>
            {t.name === "generate_image" && <button type="button" onClick={() => onRetryImage(messageId, idx, t)}>重新画图</button>}
          </div>
        );
      })}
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

function ToolImageBody({ path, onZoom, onFold }: { path: string; onZoom: (path: string) => void; onFold: () => void }) {
  const ref = useRef<HTMLSpanElement>(null);
  const inView = useInView(ref);
  const url = useImage(path, inView);
  // 还没滚入视口时留一个可观测锚点；图片被删了或挪走了加载失败后就不显示，调用记录里还看得到
  if (!inView) return <span ref={ref} style={{ display: "inline-block", width: 1, height: 1 }} />;
  return url ? (
    <span className="fold">
      <button className="msg-img" aria-label="放大图片" onClick={() => onZoom(path)}><img src={url} alt="生成的图片" /></button>
      <button className="unfold" onClick={onFold}>收起</button>
    </span>
  ) : null;
}

function ToolImage({ path, onZoom, fold }: { path: string; onZoom: (path: string) => void; fold?: boolean }) {
  // 折叠时不挂载 ToolImageBody，避免对历史原图发起 IPC 预加载
  const [open, setOpen] = useState(!fold);
  useEffect(() => setOpen(!fold), [fold]);
  if (!open) return <button className="msg-img folded" onClick={() => setOpen(true)}>图片已折叠 · 点开看</button>;
  return <ToolImageBody path={path} onZoom={onZoom} onFold={() => setOpen(false)} />;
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
  const empty = useMemo<{ sprites: Sprites; skins: Skin[]; background?: string }>(() => ({ sprites: {}, skins: [] }), []);
  const [state, setState] = useState<{ sprites: Sprites; skins: Skin[]; background?: string }>(empty);
  const held = useRef<string[]>([]);

  useEffect(() => () => {
    held.current.forEach((u) => URL.revokeObjectURL(u));
    held.current = [];
  }, []);

  useEffect(() => {
    if (!slug) {
      setState(empty);
      held.current.forEach((u) => URL.revokeObjectURL(u));
      held.current = [];
      return;
    }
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
      const loaded = await Promise.all(
        list.map(async ([name, path]) => [name, await api.readRoleFile(slug, path)] as const),
      );
      if (!live) return;
      const sprites: Sprites = {};
      for (const [name, bytes] of loaded) {
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
        urls.push(url);
        sprites[name] = url;
      }
      const prev = held.current;
      held.current = urls;
      setState({ sprites, skins, background: metas[at]?.background });
      prev.forEach((u) => URL.revokeObjectURL(u));
    })().catch(() => {
      urls.forEach((u) => URL.revokeObjectURL(u));
      if (live) {
        const prev = held.current;
        held.current = [];
        setState(empty);
        prev.forEach((u) => URL.revokeObjectURL(u));
      }
    });
    return () => {
      live = false;
    };
  }, [slug, skin, refresh, empty]);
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
