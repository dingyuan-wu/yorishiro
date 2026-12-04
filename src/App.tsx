import { Fragment, useEffect, useRef, useState } from "react";
import { api, Message, Role } from "./api";
import ImagePanel from "./ImagePanel";

const day = (unix: number) =>
  new Date(unix * 1000).toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric" });

export default function App() {
  const [roles, setRoles] = useState<Role[]>([]);
  const [slug, setSlug] = useState<string>();
  const [messages, setMessages] = useState<Message[]>([]);
  const [draft, setDraft] = useState("");
  /** 正在生成的回复；null 表示空闲 */
  const [streaming, setStreaming] = useState<string | null>(null);
  const [error, setError] = useState<string>();
  const bottom = useRef<HTMLDivElement>(null);
  const fail = (e: unknown) => setError(String(e));

  useEffect(() => {
    api
      .listRoles()
      .then((r) => {
        setRoles(r);
        setSlug(r[0]?.slug);
      })
      .catch(fail);
  }, []);

  useEffect(() => {
    if (slug) api.history(slug).then(setMessages).catch(fail);
  }, [slug]);

  useEffect(() => bottom.current?.scrollIntoView(), [messages, streaming]);

  async function send() {
    const text = draft.trim();
    if (!text || !slug || streaming !== null) return;
    setDraft("");
    setError(undefined);
    setStreaming("");
    setMessages((m) => [
      ...m,
      { id: -Date.now(), sender: "user", content: text, in_context: true, created_at: Date.now() / 1000 },
    ]);
    try {
      await api.send(slug, text, (e) => {
        if (e.type === "delta") setStreaming((s) => (s ?? "") + e.text);
        else setMessages((m) => [...m, e.message]);
      });
    } catch (e) {
      fail(e);
    } finally {
      setStreaming(null);
    }
  }

  const current = roles.find((r) => r.slug === slug);

  return (
    <div className="app">
      <nav className="roles">
        {roles.map((r) => (
          <button
            key={r.slug}
            className={r.slug === slug ? "role active" : "role"}
            // 生成中不切换，否则回复会显示到别的角色下面
            disabled={streaming !== null}
            onClick={() => setSlug(r.slug)}
            title={r.description}
          >
            <span className="avatar">{r.name.slice(0, 1)}</span>
            {r.name}
          </button>
        ))}
        <ImagePanel />
      </nav>

      <main className="chat">
        <header>{current?.name}</header>
        <div className="messages">
          {messages.map((m, i) => (
            <Fragment key={m.id}>
              {(i === 0 || day(messages[i - 1].created_at) !== day(m.created_at)) && (
                <div className="day">{day(m.created_at)}</div>
              )}
              <div className={`bubble ${m.sender}`}>{m.content}</div>
            </Fragment>
          ))}
          {streaming !== null && <div className="bubble assistant">{streaming || "…"}</div>}
          {error && <div className="error">{error}</div>}
          <div ref={bottom} />
        </div>
        <textarea
          value={draft}
          placeholder={current ? `对${current.name}说…` : ""}
          rows={2}
          autoFocus
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            // isComposing：输入法选字时的回车不发送
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              send();
            }
          }}
        />
      </main>
    </div>
  );
}
