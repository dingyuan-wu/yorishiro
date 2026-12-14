import { MutableRefObject, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, Message } from "./api";

export function useHistory(slug: string | undefined, slugRef: MutableRefObject<string | undefined>, setError: (s: string) => void) {
  const [query, setQuery] = useState<string>();
  const searchInput = useRef<HTMLInputElement>(null);
  const [messages, setMessages] = useState<Message[]>([]);
  const [results, setResults] = useState<Message[]>([]);
  const [older, setOlder] = useState<Message[]>([]);
  const [olderResults, setOlderResults] = useState<Message[]>([]);
  const [alternative, setAlternative] = useState<{ role: string; id: number; text: string }>();
  const [anchor, setAnchor] = useState<number>();
  const search = query?.trim() ?? "";
  const browsing = !!search || anchor !== undefined;
  const page = browsing ? results : messages;
  const visible = [...(browsing ? olderResults : older).filter((m) => m.id < (page[0]?.id ?? 0)), ...page];
  const pageSeq = useRef(0);
  const [more, setMore] = useState(true);
  useLayoutEffect(() => {
    setMessages([]);
    setOlder([]);
    setQuery(undefined);
    setAnchor(undefined);
  }, [slug]);
  useLayoutEffect(() => {
    const seq = ++pageSeq.current;
    setOlderResults([]);
    setResults([]);
    setMore(true);
    stick.current = true;
    if (!slug || !browsing) return;
    const timer = window.setTimeout(
      () => {
        api
          .history(slug, anchor === undefined ? undefined : anchor + 1, search)
          .then((rows) => {
            if (seq !== pageSeq.current) return;
            setResults(rows);
            if (anchor !== undefined && rows[rows.length - 1]?.id !== anchor) setError("这条消息已不存在");
          })
          .catch((e) => {
            if (seq === pageSeq.current) setError(String(e));
          });
      },
      search ? 180 : 0,
    );
    return () => window.clearTimeout(timer);
  }, [slug, search, anchor, browsing]);

  async function loadEarlier() {
    const before = visible[0]?.id;
    if (!slug || !before) return;
    const seq = ++pageSeq.current;
    try {
      const rows = await api.history(slug, before, search);
      const el = log.current;
      if (!el || seq !== pageSeq.current) return;
      const bottom = el.scrollHeight - el.scrollTop;
      stick.current = false;
      const prepend = browsing ? setOlderResults : setOlder;
      prepend((old) => [...rows, ...old]);
      setMore(rows.length === 100);
      requestAnimationFrame(() => {
        if (seq === pageSeq.current) el.scrollTop = el.scrollHeight - bottom;
      });
    } catch (e) {
      if (seq === pageSeq.current) setError(String(e));
    }
  }
  /** 这个窗口里显示着的消息，给全局事件判断「是不是我这边的」用 */
  const messagesRef = useRef<Message[]>([]);
  messagesRef.current = messages;
  /** 历史消息请求序号：切角色、新开一轮、主动开口或清空对话时递增，拦截晚回来的旧快照 */
  const historySeq = useRef(0);
  const log = useRef<HTMLDivElement>(null);
  /** 对话区里包着全部内容的那一层，用来盯高度的变化 */
  const logIn = useRef<HTMLDivElement>(null);
  /** 是不是贴着底部。往上翻了就是 false */
  const stick = useRef(true);
  const lastTop = useRef(0);
  useEffect(() => {
    if (!slug) return;
    let active = true;
    const seq = ++historySeq.current;

    // 连着点了几个角色时，晚回来的旧请求不能盖掉现在这个角色的消息
    api
      .history(slug)
      .then((m) => active && slugRef.current === slug && historySeq.current === seq && setMessages(m))
      .catch((e) => active && slugRef.current === slug && setError(String(e)));
    return () => {
      active = false;
    };
  }, [slug]);
  /** 刷新当前角色的历史消息（用于直画/重试回写数据库后同步历史条状态） */
  const refreshHistory = useCallback(async (target: string) => {
    if (slugRef.current !== target) return;
    const seq = ++historySeq.current;
    try {
      const hist = await api.history(target);
      if (slugRef.current === target && historySeq.current === seq) {
        const first = hist[0]?.id;
        const previous = messagesRef.current;
        if (first && previous.some((m) => m.id === first)) {
          const shifted = previous.filter((m) => m.id > 0 && m.id < first);
          setOlder((old) => (old.length ? [...old, ...shifted] : old));
        } else {
          setOlder([]);
          setMore(true);
        }
        setMessages(hist);
      }
    } catch {
      // 忽略刷新失败
    }
  }, []);
  const handleJump = useCallback((id: number) => {
    stick.current = false;
    setQuery(undefined);
    setAnchor(messagesRef.current.some((m) => m.id === id) ? undefined : id);
    requestAnimationFrame(() => {
      const el = document.getElementById(`m${id}`);
      el?.scrollIntoView({ block: "center", behavior: "smooth" });
      el?.classList.remove("found");
      void el?.offsetWidth;
      el?.classList.add("found");
    });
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

  return {
    messages,
    setMessages,
    messagesRef,
    historySeq,
    pageSeq,
    visible,
    page,
    more,
    loadEarlier,
    query,
    setQuery,
    searchInput,
    anchor,
    setAnchor,
    setOlder,
    results,
    setResults,
    setOlderResults,
    alternative,
    setAlternative,
    log,
    logIn,
    stick,
    lastTop,
    handleJump,
    refreshHistory,
    sent,
    lastReply,
  };
}
