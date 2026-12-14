import { MaintenanceStatus, useMaintenance } from "./Maintenance";
import { Composer, ComposerHints, useComposer, imageTag } from "./Composer";
import { CSSProperties, FormEvent, Fragment, useCallback, useEffect, useLayoutEffect, useRef, useState } from "react";
import { api, Card, CardEdit, ContextUsage, Decision, FailedTask, Message, StreamEvent, ToolRecord } from "./api";
import Settings, { Prefs } from "./Settings";
import { CopyText, Reply } from "./Rich";
import Library from "./Library";
import { Mood, MOODS, Sprite, Face } from "./Portrait";
import { MessageItem, Context, Thought, toolName, ParsedFailedStep, isImageTask, stripNarratorTag, day } from "./Messages";
import { Fold, Zoom } from "./Images";
import { useRole } from "./useRole";
import { useHistory } from "./useHistory";
import { useChat, Queued } from "./useChat";
import { BackgroundJobs, useBackgroundJobs } from "./BackgroundJobs";

const POKES = ["……", "嗯？", "在。", "？"];

/** 对话流底部展示的失败决策卡片（按角色保留，直到重试、直画或忽略） */
type FailedItem = FailedTask & { id: number; role: string; workerModel: string; sourceMessageId?: number; stepIndex: number; turnToken?: string; narrator?: boolean; anchorMessageId?: number };
type ConfirmItem = { id: number; card: Card; role?: string; bg?: boolean; decision?: Decision; edit?: CardEdit; refineText?: string; refineModel?: string; refining?: boolean; refineErr?: string };

function loadPrefs(): Prefs {
  const defaults: Prefs = { portrait: true, gaze: true, poke: true, accent: "#E3241B" };
  try {
    return { ...defaults, ...JSON.parse(localStorage.getItem("yori-prefs") ?? "{}") };
  } catch {
    return defaults;
  }
}

export default function App() {
  const { roles, current, slug, setSlug, slugRef, rolesRef, reloadRoles, nextRole, avatars, previews, setPreviews, unread, setUnread, skin, setSkin, sprites, skins, background, settings, setSettings, error, setError } = useRole();
  const { messages, setMessages, messagesRef, historySeq, pageSeq, visible, page, more, loadEarlier, query, setQuery, searchInput, anchor, setAnchor, setOlder, results, setResults, setOlderResults, alternative, setAlternative, log, logIn, stick, lastTop, handleJump, refreshHistory, sent, lastReply } = useHistory(slug, slugRef, setError);
  useEffect(() => setUnread((u) => u.filter((r) => r !== slug)), [slug]);
  /** 正在执行「画这一段」的历史消息 id */
  const [drawingMsgId, setDrawingMsgId] = useState<number>();
  const { busy, queue, setQueue, replyNarrator, said, setSaid, streaming, replying, activity, liveImages, liveThinking, receive, turnKey, startTurn, finishTurn } = useChat(run);
  const busyRef = useRef(false);
  const [confirms, setConfirms] = useState<ConfirmItem[]>([]);
  /** 办事模型 0 工具拒答/未执行的失败任务卡片（按角色常驻对话流底部，等待用户决策或重试） */
  const [failedTasks, setFailedTasks] = useState<FailedItem[]>([]);
  const failedId = useRef(0);
  const [mood, setMoodState] = useState<Mood>("idle");
  const [bubble, setBubble] = useState({ text: "", on: false });
  const [toast, setToast] = useState({ text: "", on: false });
  const [prefs, setPrefsState] = useState(loadPrefs);
  /** 资料库开没开；version 在每轮对话结束后加一，让它重新读 */
  const [library, setLibrary] = useState(false);
  const [libVersion, setLibVersion] = useState(0);
  /** 正在放大看的图片（路径） */
  const [zoom, setZoom] = useState<string>();
  /** 下一次发给模型的上下文的组成 */
  const [usage, setUsage] = useState<ContextUsage>();
  const maintenance = useMaintenance(slug);
  const [compacting, setCompacting] = useState<string>();
  /** 猜的下一句：接在哪条回复后面、是什么 */
  const [suggestion, setSuggestion] = useState<{ after: number; text: string }>();
  /** 还没做完的任务清单，和正在后台做的事 */
  const [plan, setPlan] = useState<string[]>([]);
  /** 可用的模型名，和这次运行里选的主模型（不存盘，重开应用回到默认的） */
  const [models, setModels] = useState<{ name: string; thinking: boolean }[]>([]);
  const [chatOnly, setChatOnly] = useState(false);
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
  const moodRef = useRef<Mood>("idle");
  const timers = useRef<Record<string, number>>({});
  const pokes = useRef(0);
  /** 正在看的就是在回复的那个角色：这时才显示流式内容、确认卡片、进度 */
  const live = busy && replying === slug;
  // 当前模型的思考能不能开关：不能的话不管之前选过什么都不发
  const canThink = models.some((m) => m.name === model && m.thinking);
  busyRef.current = busy;
  // 会话列表折叠成只剩头像的一窄条，记在本地
  const [rail, setRailState] = useState(() => localStorage.getItem("yori.roster") === "rail");
  const setRail = (on: boolean) => {
    localStorage.setItem("yori.roster", on ? "rail" : "full");
    setRailState(on);
  };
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

  const composer = useComposer(slug, slugRef, current, setError, flash);
  const { input, draft, pasted, setDraft, setPasted, draftRef, pastedRef, pasteNo, pasteId, recall, setMentionIdx, setMentionDismissed, attachImages } = composer;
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

  // 上下文的组成：换角色、消息有变化（包括标记「不像她」）、设置关掉之后都重新算。这个角色正在生成时不算；
  // 别的角色在生成时照算，不然换过来看到的还是那个角色的
  useEffect(() => {
    if (!slug || settings || (streaming !== null && replying === slug)) return;
    let active = true;
    api.contextUsage(slug).then((u) => active && slugRef.current === slug && setUsage(u)).catch(() => {});
    return () => {
      active = false;
    };
  }, [slug, messages, settings, streaming === null, replying, maintenance.current?.stage === "done"]);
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
  const { jobs, setJobs, pendingDrawByMsg } = useBackgroundJobs(slug, { slugRef, rolesRef, setMessages, setOlder, setOlderResults, setResults, setLibVersion, setUnread, flash });
  useLayoutEffect(toBottom, [results, messages, streaming, error, activity, liveImages, confirms, failedTasks, plan, jobs, liveThinking]);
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

  useEffect(() => {
    let active = true;
    const offConfirm = api.onConfirm(({ id, role, card }) => {
      if (!active) return;
      setConfirms((l) => (l.some((c) => c.id === id) ? l : [...l, { id, card, role, bg: true }]));
      if (role !== slugRef.current) {
        const name = rolesRef.current.find((r) => r.slug === role)?.name ?? role;
        flash(`${name}在等你确认，切回去看看`);
      }
    });
    const resolved = new Set<number>();
    let syncing = true;
    const offResolved = api.onConfirmResolved((id) => {
      if (syncing) resolved.add(id);
      if (active) setConfirms((l) => l.filter((c) => c.id !== id));
    });
    void Promise.all([offConfirm, offResolved]).then(() => api.pendingCards()).then((cards) => {
      if (!active) return;
      setConfirms((old) => [...old, ...cards.filter((c) => !resolved.has(c.id) && !old.some((x) => x.id === c.id))
        .map((c) => ({ ...c, bg: true }))]);
    }).catch((e) => active && flash(String(e))).finally(() => { syncing = false; });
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
      if (j.excluded) {
        const patch = (all: Message[]) => all.map((m) => m.id === j.id ? { ...m, in_context: false } : m);
        setMessages(patch);
        setOlder(patch);
        setOlderResults(patch);
        setResults(patch);
      }
      // 用户已经在说下一句、她已经在想了，就不打断
      // 判定结果是发给所有窗口的：不是这个窗口里的回复就不动立绘
      if (!busyRef.current && j.mood !== "calm" && messagesRef.current.some((m) => m.id === j.id)) setMood(j.mood === "pleased" ? "pleased" : "poke", 2600);
    });
    return () => {
      active = false;
      void off.then((f) => f(), () => {});
    };
  }, [setMood]);

  // 再开一个窗口：默认是下一个角色，方便同时和两个人聊；只有一个角色时开的还是她
  function newWindow() {
    if (!slug) return;
    const i = roles.findIndex((r) => r.slug === slug);
    api.newWindow(roles[(i + 1) % roles.length]?.slug ?? slug).catch((e) => flash(String(e)));
  }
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
      else if (mod && k === "f") {
        setAnchor(undefined);
        setQuery((q) => q ?? "");
        requestAnimationFrame(() => searchInput.current?.select());
      }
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
    const lines = current?.pokes?.length ? current.pokes : POKES;
    const n = ++pokes.current;
    setBubble({ text: lines[(n - 1) % lines.length], on: true });
    later("bubble", 2400, () => setBubble((b) => ({ ...b, on: false })));
    setMood(n % lines.length === 0 ? "pleased" : "poke", 1900);
    // 重新触发动画
    portrait.current?.classList.remove("hit");
    void portrait.current?.offsetWidth;
    portrait.current?.classList.add("hit");
  }

  /** 发出去：先进队列。她正在回复（不管是谁）时就排着，轮到了再发 */
  function send(e: FormEvent) {
    e.preventDefault();
    if (slug && (compacting === slug || (maintenance.active && maintenance.current?.kind === "compact"))) {
      flash("正在手动压缩，草稿已保留，请稍后发送");
      return;
    }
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
      if (text === "/prompt" && !images.length) {
        flash("请描述想要的画面");
        return;
      }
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
    setQuery(undefined);
    setAnchor(undefined);
    setDraft("");
    setPasted([]);
    pasteNo.current = 0;
    setMentionIdx(0);
    setMentionDismissed(false);
    setSuggestion(undefined);
    recall.current = undefined;
    setError(undefined);
    // 模型和思考开关按发出时的算
    setQueue((q) => [...q, { key: Date.now() + Math.random(), role: slug, text, images, model, chatOnly: chatOnly && !text.startsWith("/"), think: canThink ? think : undefined, narrator }]);
  }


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
      if (ev.type === "warning") return flash(ev.text);
      receive(ev);
      if (ev.type === "delta") {
        onTalking();
        if (here() && !opts.narrator) setMood("talk");
      } else if (ev.type === "thinking" || ev.type === "image") {
        return;
      } else if (ev.type === "tool") {
        if (ev.args && here() && !opts.narrator) {
          try {
            setPlan(String(JSON.parse(ev.args).steps ?? "").split("\n").map((l) => l.trim().replace(/^- /, "")).filter((l) => /^\[[ xX]\]/.test(l)));
          } catch {
            // 参数不是合法的 JSON 时后端已经报错给模型了，这里不用管
          }
        }
        if (ev.status === "start" && here() && !opts.narrator) setMood("think");
      } else if (ev.type === "confirm") {
        setConfirms((l) => l.some((c) => c.id === ev.id) ? l : [...l, { id: ev.id, card: ev.card, role: target }]);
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


  async function run({ regenerate, chatOnly: direct, key, role: target, text, images, model: turnModel, think: turnThink, narrator }: Queued) {
    // 这一轮属于发出时的角色。中途换去看别的角色，下面的事件都只认它
    const here = () => slugRef.current === target;
    const name = rolesRef.current.find((r) => r.slug === target)?.name ?? target;
    startTurn(target, String(key), !!narrator);
    if (here()) {
      ++historySeq.current;
      if (!narrator) setMood("think");
      if (!regenerate) setMessages((m) => [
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
      if (regenerate) {
        const text = await api.regenerate(String(key), target, regenerate, turnModel, handler);
        if (text) setAlternative({ role: target, id: regenerate, text });
      } else if (narrator) {
        await api.sendNarrator(String(key), target, text, turnModel, images, turnThink, handler);
      } else {
        await api.send(String(key), target, text, turnModel, images, turnThink, handler, direct);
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
      if (here()) await refreshHistory(target);
      // 发送失败且尚未收到回复时，若输入框为空则恢复草稿与图片，避免用户输入丢失
      if (!regenerate && failed && !talking && here() && !draftRef.current && pastedRef.current.length === 0) {
        const restored = images.map((src, idx) => ({ id: ++pasteId.current, n: idx + 1, src }));
        pasteNo.current = restored.length;
        const prefix = restored.map((p) => imageTag(p.n)).join("");
        const body = prefix ? (text ? `${prefix} ${text}` : prefix) : text;
        setPasted(restored);
        setDraft(narrator ? `@旁白 ${body}` : body);
      }
      finishTurn();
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
    startTurn(target, key, !!item.narrator);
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
      if (here()) await refreshHistory(target);
      finishTurn();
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

  const openDraft = useCallback(async (sourceMessageId: number, prompt: string, withMe: boolean) => {
    const target = slugRef.current;
    if (!target) return;
    try {
      await api.queueImageTask(target, prompt, { sourceMessageId, withMe, model });
    } catch (e) {
      flash(String(e));
    }
  }, [model, flash, slugRef]);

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
      if (updated) {
        const patch = (all: Message[]) => all.map((m) => m.id === mid ? { ...m, steps: updated } : m);
        setMessages(patch);
        setOlder(patch);
        setOlderResults(patch);
        setResults(patch);
      }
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
      const patch = (all: Message[]) => all.map((x) => x.id === m.id ? { ...x, in_context: !m.in_context } : x);
      setMessages(patch);
      setOlder(patch);
      setOlderResults(patch);
      setResults(patch);
      if (m.channel !== "narrator" && m.in_context) setMood("poke", 1900);
    } catch (e) {
      flash(String(e));
    }
  }, [flash, setMood]);

  const closeSettings = useCallback(() => setSettings(false), []);
  const handleReset = useCallback(() => {
    ++historySeq.current;
    ++pageSeq.current;
    setMessages([]);
    setAlternative(undefined);
    setQuery(undefined);
    setAnchor(undefined);
    setOlder([]);
    setPlan([]);
    setSuggestion(undefined);
    setFailedTasks((l) => l.filter((x) => x.role !== slugRef.current));
    setJobs((l) => l.filter((j) => j.role !== slugRef.current || j.state === "waiting" || j.state === "running"));
    setLibVersion((v) => v + 1);
  }, []);
  // 猜的下一句只在它接着的那条回复还是最新一条、而且没在生成时才显示
  const editMessage = useCallback((m: Message) => {
    if (draftRef.current || pastedRef.current.length) return flash("请先处理输入框里的草稿");
    setDraft((m.channel === "narrator" ? "@旁白 " : "") + m.content);
    if (m.images.length) flash("已复制文字，图片请点开后重新引用");
    input.current?.focus();
  }, [flash, setDraft, draftRef, pastedRef, input]);

  const regenerateMessage = useCallback((m: Message) => {
    if (!slug) return;
    setAlternative(undefined);
    setError(undefined);
    setQueue((q) => [...q, { key: Date.now() + Math.random(), role: slug, model, regenerate: m.id, text: "", images: [] }]);
  }, [slug, model, setAlternative, setError, setQueue]);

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
                busy={busy || compacting === slug || maintenance.active}
                onCompact={async () => {
                  const target = slug;
                  if (!target) return;
                  setCompacting(target);
                  try {
                    const n = await api.compact(target);
                    flash(n ? `压缩了 ${n} 条，之后靠摘要` : "没有可以压缩的");
                    const u = await api.contextUsage(target);
                    if (slugRef.current === target) setUsage(u);
                  } catch (e) {
                    flash(String(e));
                  } finally {
                    setCompacting(undefined);
                  }
                }}
              />
            )}

            <ul className="specs">
              <li><span>MOOD</span><i /><span id="mood">{MOODS[mood]}</span></li>
              <li><span>MESSAGES</span><i /><span>已加载 {visible.length} 条</span></li>
            </ul>
            </div>
          </div>
        </aside>

        <main className="chat">
          <div className="bar">
            <h1>
              <button onClick={nextRole} title={roles.length > 1 ? "切换角色（⌘K）" : undefined}>{title}</button>
            </h1>
            <button type="button" className="sub" aria-pressed={chatOnly}
              title="纯聊天跳过编排和工具，显式技能与旁白仍按原流程处理"
              onClick={() => setChatOnly((v) => !v)}><i />{chatOnly ? "纯聊天" : "主线对话"}</button>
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
          {query !== undefined && (
            <div className="history-search">
              <input type="search" ref={searchInput} value={query} aria-label="搜索聊天记录" placeholder="搜索聊天记录"
                onChange={(e) => { setQuery(e.target.value); }}
                onKeyDown={(e) => { if (e.key === "Escape") { e.preventDefault(); setQuery(undefined); input.current?.focus(); } }} />
              <span role="status">{visible.length} 条已加载</span>
              <button type="button" onClick={() => setQuery(undefined)}>关闭</button>
            </div>
          )}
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
            {anchor !== undefined && <button type="button" onClick={() => setAnchor(undefined)}>返回最新消息</button>}
            {more && page.length >= 100 && <button type="button" className="unlike" onClick={loadEarlier}>加载更早的消息</button>}
            {visible.map((m, i) => (
              <MessageItem
                key={m.id}
                m={m}
                showDay={i === 0 || day(visible[i - 1].created_at) !== day(m.created_at)}
                isLast={m.id === lastReply}
                onEdit={editMessage}
                onRegenerate={slug && m.id > 0 && !m.steps && !m.tools.length && m.channel === "role" && m.in_context ? regenerateMessage : undefined}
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
                onDraft={openDraft}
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
              const choices = card.ref_groups ?? [];
              const group = choices.find((g) => g.label === edit?.ref_group) ?? choices[0];
              const hasZhLine = card.lines.some(([k]) => k === "中文");
              return (
              <section className="card" key={id} aria-label={`系统：${card.title}前确认`}>
                <header><span>SYSTEM</span><span>{card.risk === "external" ? "每次都要确认" : "执行前确认"}</span></header>
                <strong>{card.title}</strong>
                {card.lines.map(([label, value], n) =>
                  label === "参考图" && group && choices.length > 1 ? (
                    <div key={label} className="card-sizes">
                      <b>{label}</b>
                      <div>
                        <select className="model-pick" aria-label="角色参考图组合" value={group.label} disabled={!!refining}
                          onChange={(e) => {
                            const ref_group = e.currentTarget.value;
                            setConfirms((list) => list.map((c) => c.id === id ? { ...c, edit: { ...c.edit, ref_group } } : c));
                          }}>
                          {choices.map((g, i) => <option key={g.label} value={g.label}>{g.label} · {g.count} 张{i === 0 ? "（推荐）" : ""}</option>)}
                        </select>
                        {value.includes("没有找到") && <small className="card-note">未找到上传图，使用角色参考图</small>}
                        {group.label.startsWith("私密") && <small className="card-note">确认后会将本组私密图片发送给下方标明的生图服务，仅本次使用。</small>}
                      </div>
                    </div>
                  ) : card.editable && n === 0 ? (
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

          {maintenance.current && <MaintenanceStatus state={maintenance.current} />}
          <ComposerHints composer={composer} />
          <BackgroundJobs {...{ slug, jobs, setJobs, pendingDrawByMsg, handleJump, setZoom, flash }} />
          {alternative && alternative.role === slug && (
            <section className="alternate-reply" aria-label="备选回复">
              <b>消息 #{alternative.id} 的备选回复 · 未写入对话</b>
              <CopyText text={alternative.text} />
              <button type="button" onClick={() => setAlternative(undefined)}>关闭</button>
              <Reply text={alternative.text} />
            </section>
          )}
          <Composer {...{ composer, title, current, send, hint, sent, busy, live, turnKey, setMood, later, moodRef }} />
        </main>
      </div>
      {zoom && <Zoom path={zoom} onClose={() => setZoom(undefined)} onAttach={(blob) => {
        if (slug === slugRef.current) attachImages([blob]);
      }} onError={() => flash("图片读取失败")} />}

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

/** 会话列表里的时间：今天的显示几点几分，更早的显示几月几日 */
const stamp = (unix: number) => {
  const d = new Date(unix * 1000);
  return d.toDateString() === new Date().toDateString() ? d.toLocaleTimeString("zh-CN", { hour: "2-digit", minute: "2-digit", hour12: false }) : `${d.getMonth() + 1}月${d.getDate()}日`;
};
