import { ClipboardEvent, FormEvent, MutableRefObject, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { api, Role } from "./api";
import type { Mood } from "./Portrait";

/** 一句话最多带几张图，和后端的上限一致 */
const MAX_PASTED = 4;
const MAX_IMAGE_BYTES = 10 * 1024 * 1024;
type PastedImg = { id: number; n: number; src: string };
export const imageTag = (n: number) => `[图片 #${n}]`;

export function useComposer(
  slug: string | undefined,
  slugRef: MutableRefObject<string | undefined>,
  current: Role | undefined,
  setError: (error?: string) => void,
  flash: (text: string) => void,
) {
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
  /** 用上下键翻看以前发过的话：翻到第几条（0 是最近一条），以及翻之前框里的内容 */
  const recall = useRef<{ at: number; draft: string }>();
  const input = useRef<HTMLTextAreaElement>(null);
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
      {
        handle: "旁白",
        aliases: ["旁白", "pb", "pangbai", "narrator", "dm", "导演"],
        desc: "直接指挥场外旁白（角色无感：画图、描写、查资料）",
        narrator: true,
      },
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
    attachImages(files);
  }

  function attachImages(files: Blob[]) {
    input.current?.focus();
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
      if (!document.execCommand("insertText", false, tag)) setDraft((d) => d + tag);
      // 先占上位置（还没读完的 src 是空的），读完再填。读完时换了角色，就填进那个角色存着的草稿
      const owner = slug;
      setPasted((l) => [...l, { id, n, src: "" }]);
      const reader = new FileReader();
      reader.onload = () => {
        const fill = (l: PastedImg[]) => l.map((p) => (p.id === id && !p.src ? { ...p, src: String(reader.result) } : p));
        if (slugRef.current === owner) setPasted(fill);
        else if (owner && drafts.current[owner])
          drafts.current[owner] = { ...drafts.current[owner], pasted: fill(drafts.current[owner].pasted) };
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

  return {
    input,
    draft,
    pasted,
    setDraft,
    setPasted,
    draftRef,
    pastedRef,
    pasteNo,
    pasteId,
    recall,
    setMentionIdx,
    setMentionDismissed,
    attachImages,
    onPaste,
    setSkills,
    mentionHints,
    activeMention,
    pickMention,
    skillHints,
    isNarratorDraft,
  };
}

type Draft = ReturnType<typeof useComposer>;

export function ComposerHints({ composer }: { composer: Draft }) {
  const { input, draft, isNarratorDraft, setDraft, mentionHints, activeMention, setMentionIdx, pickMention, skillHints } = composer;
  return (
    <>
      {isNarratorDraft && (
        <label className="draft-mode">
          <input type="checkbox" checked={/^@旁白\s+\/prompt(?:\s|$)/.test(draft)} onChange={(e) => {
            const body = draft.replace(/^@旁白\s*/, "").replace(/^\/prompt(?:\s+|$)/, "");
            setDraft(e.currentTarget.checked ? "@旁白 /prompt " + body : "@旁白 " + body);
            input.current?.focus();
          }} />
          只写提示词 <small>选好后手动确认出图</small>
        </label>
      )}
      {mentionHints.length > 0 && (
        <ul className="skill-hints mention-hints" role="listbox" aria-label="点名对象">
          {mentionHints.map((m, idx) => (
            <li key={m.handle} className={idx === activeMention ? "active" : undefined}>
              <button
                type="button"
                role="option"
                aria-selected={idx === activeMention}
                onMouseEnter={() => setMentionIdx(idx)}
                onClick={() => pickMention(m.handle)}
              >
                <b>@{m.handle}</b>
                <span>{m.desc}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
      {skillHints.length > 0 && (
        <ul className="skill-hints" aria-label="技能">
          {skillHints.map((s) => (
            <li key={s.name}>
              <button
                type="button"
                onClick={() => {
                  setDraft(`/${s.name} `);
                  input.current?.focus();
                }}
              >
                <b>/{s.name}</b>
                <span>{s.description}</span>
              </button>
            </li>
          ))}
        </ul>
      )}
    </>
  );
}

export function Composer({
  composer,
  title,
  current,
  send,
  hint,
  sent,
  busy,
  live,
  turnKey,
  setMood,
  later,
  moodRef,
}: {
  composer: Draft;
  title: string;
  current?: Role;
  send: (e: FormEvent) => void;
  hint: string;
  sent: string[];
  busy: boolean;
  live: boolean;
  turnKey: MutableRefObject<string | undefined>;
  setMood: (m: Mood) => void;
  later: (key: string, ms: number, fn: () => void) => void;
  moodRef: MutableRefObject<Mood>;
}) {
  const {
    input,
    draft,
    setDraft,
    recall,
    setMentionIdx,
    setMentionDismissed,
    onPaste,
    setSkills,
    mentionHints,
    activeMention,
    pickMention,
    skillHints,
    isNarratorDraft,
  } = composer;
  return (
    <form id="composer" className={isNarratorDraft ? "narr-mode" : undefined} onSubmit={send}>
      <button
        type="button"
        className={isNarratorDraft ? "to-pill narr" : "to-pill"}
        title={
          isNarratorDraft
            ? `发给旁白（${current?.name ?? "角色"}无感），点击切回对${current?.name ?? "她"}说`
            : "点击一键切到 @旁白（角色无感），或在框内输入 @ 快速选择"
        }
        onClick={() => {
          setMentionIdx(0);
          setMentionDismissed(false);
          setDraft((d) => (/^@旁白(?:\s|$)/.test(d) ? d.replace(/^@旁白\s*(?:\/prompt(?:\s+|$))?/, "") : `@旁白 ${d.replace(/^@\S+\s*/, "")}`));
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
          if (next === "/")
            api
              .listSkills()
              .then(setSkills)
              .catch(() => {});
          if (busy || /^@旁白(?:\s|$)/.test(next)) return;
          setMood("listen");
          later("typing", 1300, () => moodRef.current === "listen" && setMood("idle"));
        }}
      />
      {live && !draft.trim() ? (
        <button type="button" className="stop" aria-label="停止生成" onClick={() => turnKey.current && api.cancel(turnKey.current)}>
          <svg width="14" height="14" viewBox="0 0 14 14" aria-hidden="true">
            <rect width="14" height="14" rx="3" fill="currentColor" />
          </svg>
        </button>
      ) : (
        <button aria-label="发送">
          <svg
            width="18"
            height="18"
            viewBox="0 0 24 24"
            fill="none"
            stroke="currentColor"
            strokeWidth="2.4"
            strokeLinecap="round"
            strokeLinejoin="round"
            aria-hidden="true"
          >
            <path d="M12 19V5M6 11l6-6 6 6" />
          </svg>
        </button>
      )}
    </form>
  );
}
