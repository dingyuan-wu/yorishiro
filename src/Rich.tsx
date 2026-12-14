import { Fragment, lazy, memo, ReactNode, Suspense, useState } from "react";
import { api } from "./api";
const Formula = lazy(() => import("./Formula").catch(() => ({
  default: ({ src }: { src: string; display: boolean }) => <code title="公式组件加载失败">{src}</code>,
})));

export function CopyText({ text }: { text: string }) {
  const [label, setLabel] = useState("复制");
  return <button type="button" className="unlike" onClick={async () => {
    try {
      await navigator.clipboard.writeText(text);
      setLabel("已复制");
    } catch {
      setLabel("复制失败");
    }
    setTimeout(() => setLabel("复制"), 1600);
  }}>{label}</button>;
}

function ChatLink({ href, label }: { href: string; label?: string }) {
  const [failed, setFailed] = useState(false);
  let url: URL;
  try {
    url = new URL(href);
  } catch {
    return <>{href}</>;
  }
  if (!["https:", "http:"].includes(url.protocol) || url.username || url.password) return <>{href}</>;
  return <><button className="chat-link" type="button" title={url.href}
    onClick={() => api.openChatLink(url.href).catch(() => setFailed(true))}>
    {label ? label + " ↗ " + url.host : href}
  </button>{failed && <span role="status"> 无法打开链接</span>}</>;
}

// $…$ 行内公式、$$…$$ 独占一块的公式用 KaTeX 排（限制尺寸，模型写不出盖住整个界面的色块）。开头 $ 后不跟空白、结尾 $ 前不跟空白且后面不跟数字，
// 这样「$5 和 $10」这种钱数不会被当成公式；写错的公式 KaTeX 会标红显示，不会报错
const math = (src: string, display: boolean, key: number) => (
  <Suspense key={key} fallback={<span>{src}</span>}>
    <Formula src={src} display={display} />
  </Suspense>
);

// 全角括号里是一整句（以。！？…结尾）的，是角色没说出口的内心活动，显示成灰色；「（含鞋跟）」这种注释不算
function inline(s: string): ReactNode[] {
  return s.split(/(\[[^\]\n]+\]\(https?:\/\/[^\s)]+\)|https?:\/\/[^\s<>()，。！？、]+|`[^`\n]+`|\$\$[^$\n]+\$\$|\$(?!\s)[^$\n]*?[^\s$]\$(?!\d)|\*\*[^*\n]+\*\*|（[^（）\n]*[。！？…]）)/).map((p, i) => {
    if (i % 2 === 0) return p;
    if (p.startsWith("http")) return <ChatLink key={i} href={p} />;
    if (p.startsWith("[")) {
      const at = p.indexOf("](");
      return <ChatLink key={i} label={p.slice(1, at)} href={p.slice(at + 2, -1)} />;
    }
    if (p.length > 2 && p.startsWith("`") && p.endsWith("`")) return <code key={i}>{p.slice(1, -1)}</code>;
    if (p.length > 4 && p.startsWith("$$") && p.endsWith("$$")) return math(p.slice(2, -2), true, i);
    if (p.length > 2 && p.startsWith("$") && p.endsWith("$")) return math(p.slice(1, -1), false, i);
    if (p.length > 4 && p.startsWith("**") && p.endsWith("**")) return <strong key={i}>{inline(p.slice(2, -2))}</strong>;
    if (p.startsWith("（") && p.endsWith("）")) return <span key={i} className="thought">{p}</span>;
    return p;
  });
}

const OL_RE = /^\s*\d+(?:[.)]\s+|、\s*)/;

const kind = (line: string) =>
  !line.trim() ? "blank" : /^\s*\|/.test(line) ? "table" : /^\s*[-*•]\s+/.test(line) ? "ul" : OL_RE.test(line) ? "ol" : /^#{1,6}\s/.test(line) ? "h" : "p";

/** 表格的一行切成格子。反引号里的 | 是内容，不是分隔 */
const cells = (line: string) =>
  (line.trim().replace(/^\||\|$/g, "").match(/(?:`[^`]*`|[^|])+/g) ?? []).map((c) => c.trim());

/** 把连续的同类行并成一块。 */
function blocks(text: string) {
  const out: { kind: string; lines: string[] }[] = [];
  for (const line of text.split("\n")) {
    const k = kind(line);
    const last = out[out.length - 1];
    if (k === "blank") out.push({ kind: "blank", lines: [] });
    else if (last?.kind === k && k !== "h") last.lines.push(line);
    else out.push({ kind: k, lines: [line] });
  }
  return out.filter((b) => b.kind !== "blank");
}

export type ReplySegment = { kind: "narr" | "thought" | "her"; text: string };

/** 整行都是内心想法（全角括号包住、以句末标点结尾） */
const STANDALONE_THOUGHT_RE = /^（([^（）\n]*[。！？…])）$/;

/** 跟在旁白后面的第三人称续写段（模型写多段旁白时偶发漏写「旁白：」）：以单数「她」开头、不含第一人称「我」及问号/引号/Markdown 标记 */
function isNarrationContinuation(line: string): boolean {
  const t = line.trim();
  if (!t || !/^她(?!们)/.test(t)) return false;
  if (t.includes("我") || t.includes("？") || t.includes("?")) return false;
  if (/^[「『“"'（(#\-*•|>]/.test(t)) return false;
  return true;
}

/** 旁白外层如果被模型整段套了括号，去掉外层括号（旁白靠左竖线区分，不再用括号） */
function unwrapOuterParens(t: string): string {
  const s = t.trim();
  if ((s.startsWith("（") && s.endsWith("）")) || (s.startsWith("(") && s.endsWith(")"))) {
    const inner = s.slice(1, -1).trim();
    if (inner && !/[（）()]/.test(inner)) return inner;
  }
  return s;
}

/**
 * 把角色回复拆成三类互不混淆的片段：
 * - `narr`：以「旁白：」开头的动作/场景描写（以及紧随其后漏写前缀的第三人称「她…」续段）
 * - `thought`：独立成行的内心想法 `（…。）`
 * - `her`：她说出口的话（行内夹带的心声仍留在台词气泡里以斜体柔灰显示）
 */
export function splitNarration(text: string): ReplySegment[] {
  const out: ReplySegment[] = [];
  const push = (kind: ReplySegment["kind"], line: string, sep = "\n") => {
    const last = out[out.length - 1];
    if (last && last.kind === kind && kind !== "thought") {
      last.text += sep + line;
    } else {
      out.push({ kind, text: line });
    }
  };
  let inFence = false;
  let pendingBlank = false;
  for (const raw of text.split("\n")) {
    const fences = raw.match(/```/g)?.length ?? 0;
    if (inFence || /^\s*```/.test(raw)) {
      push("her", raw, pendingBlank ? "\n\n" : "\n");
      pendingBlank = false;
      if (fences % 2 === 1) inFence = !inFence;
      continue;
    }
    if (!raw.trim()) {
      pendingBlank = true;
      continue;
    }
    for (const line of raw.replace(/([^\n])[ \t]*(旁白\s*[:：])/g, "$1\n$2").split("\n")) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      const m = trimmed.match(/^旁白\s*[:：]\s*(.*)$/);
      if (m) {
        const body = unwrapOuterParens(m[1]);
        if (body) push("narr", body, "\n\n");
        pendingBlank = false;
        continue;
      }
      const tm = trimmed.match(STANDALONE_THOUGHT_RE);
      if (tm) {
        out.push({ kind: "thought", text: tm[1].trim() });
        pendingBlank = false;
        continue;
      }
      const last = out[out.length - 1];
      if (last?.kind === "narr" && isNarrationContinuation(trimmed)) {
        push("narr", trimmed, pendingBlank ? "\n\n" : "\n");
        pendingBlank = false;
        continue;
      }
      push("her", line, pendingBlank ? "\n\n" : "\n");
      pendingBlank = false;
    }
    if (fences % 2 === 1) inFence = !inFence;
  }
  return out.filter((s) => s.text.trim());
}

/** 角色的一条回复：对白用白底气泡、旁白用左竖线无框场景块、独立内心想法用虚线斜体心声胶囊。`id` 挂在第一段上，跳转定位用 */
export const Reply = memo(function Reply({ text, id, out }: { text: string; id?: string; out?: boolean }) {
  const segs = splitNarration(text);
  const dim = out ? " out" : "";
  if (!segs.length) return <div id={id} className={`msg her${dim}`}><Rich text={text} /></div>;
  return (
    <>
      {segs.map((s, k) => {
        const keyId = k ? undefined : id;
        if (s.kind === "narr") {
          return (
            <div key={k} id={keyId} className={`msg narr${dim}`}>
              {s.text.split(/\n{2,}/).map((p, pi) => <p key={pi}>{p}</p>)}
            </div>
          );
        }
        if (s.kind === "thought") {
          return <div key={k} id={keyId} className={`msg inner${dim}`}><span>{s.text}</span></div>;
        }
        return <div key={k} id={keyId} className={`msg her${dim}`}><Rich text={s.text} /></div>;
      })}
    </>
  );
});

/** 角色回复的正文。 */
const Rich = memo(function Rich({ text }: { text: string }) {
  // 奇数段是 ``` 围起来的代码；没写完的（还在流式输出）也按代码显示
  const parts = text.split(/```[^\n]*\n?([\s\S]*?)(?:```|$)/);
  return (
    <>
      {parts.map((part, i) =>
        i % 2 ? (
          part.trim() && <pre key={i}><CopyText text={part} /><code>{part.replace(/\n$/, "")}</code></pre>
        ) : (
          blocks(part).map((b, j) => {
            const key = `${i}.${j}`;
            if (b.kind === "ul") return <ul key={key}>{b.lines.map((l, n) => <li key={n}>{inline(l.replace(/^\s*[-*•]\s+/, ""))}</li>)}</ul>;
            if (b.kind === "ol") return <ol key={key}>{b.lines.map((l, n) => <li key={n}>{inline(l.replace(OL_RE, ""))}</li>)}</ol>;
            if (b.kind === "table") {
              // 第二行是 |---|---| 时第一行是表头；还在流式输出、只来了一行时先按普通行显示
              const head = /^[\s|:-]+$/.test(b.lines[1] ?? "") && b.lines[1].includes("-");
              const rows = b.lines.filter((_, n) => !(head && n === 1)).map(cells);
              return (
                <div key={key} className="table">
                  <table>
                    {head && <thead><tr>{rows[0].map((c, n) => <th key={n}>{inline(c)}</th>)}</tr></thead>}
                    <tbody>{rows.slice(head ? 1 : 0).map((r, n) => <tr key={n}>{r.map((c, m) => <td key={m}>{inline(c)}</td>)}</tr>)}</tbody>
                  </table>
                </div>
              );
            }
            if (b.kind === "h") return <p key={key} className="h">{inline(b.lines[0].replace(/^#+\s+/, ""))}</p>;
            return <p key={key}>{b.lines.map((l, n) => <Fragment key={n}>{n > 0 && <br />}{inline(l)}</Fragment>)}</p>;
          })
        ),
      )}
    </>
  );
});

export default Rich;
