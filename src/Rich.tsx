import { Fragment, memo, ReactNode } from "react";
import katex from "katex";
import "katex/dist/katex.min.css";

// ponytail: 只认回复里常见的几样（段落、列表、标题、代码、加粗、表格），不是完整的 Markdown。
// 出现链接这些认不出的写法时原样显示；要完整支持时换成一个 Markdown 库。

// $…$ 行内公式、$$…$$ 独占一块的公式用 KaTeX 排（限制尺寸，模型写不出盖住整个界面的色块）。开头 $ 后不跟空白、结尾 $ 前不跟空白且后面不跟数字，
// 这样「$5 和 $10」这种钱数不会被当成公式；写错的公式 KaTeX 会标红显示，不会报错
const math = (src: string, display: boolean, key: number) => (
  <span key={key} className={display ? "math display" : "math"}
    dangerouslySetInnerHTML={{ __html: katex.renderToString(src, { displayMode: display, throwOnError: false, trust: false, maxSize: 10, maxExpand: 100 }) }} />
);

// 全角括号里是一整句（以。！？…结尾）的，是角色没说出口的内心活动，显示成灰色；「（含鞋跟）」这种注释不算
function inline(s: string): ReactNode[] {
  return s.split(/(`[^`\n]+`|\$\$[^$\n]+\$\$|\$(?!\s)[^$\n]*?[^\s$]\$(?!\d)|\*\*[^*\n]+\*\*|（[^（）\n]*[。！？…]）)/).map((p, i) => {
    if (i % 2 === 0) return p;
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

/**
 * 以「旁白：」开头的一行是一段旁白，其余连着的行是她说的话；写在一行中间的「旁白：」也从那里切开。
 * 旁白只认这一行：模型写完旁白常常不空行就接着说话，跨行算旁白会把话吞进去。多段旁白就写多行「旁白：」
 */
export function splitNarration(text: string) {
  const out: { narr: boolean; text: string }[] = [];
  const pushSpeech = (line: string) => {
    const last = out[out.length - 1];
    if (last && !last.narr) last.text += "\n" + line;
    else out.push({ narr: false, text: line });
  };
  let inFence = false;
  for (const raw of text.split("\n")) {
    const fences = raw.match(/```/g)?.length ?? 0;
    if (inFence || /^\s*```/.test(raw)) {
      pushSpeech(raw);
      if (fences % 2 === 1) inFence = !inFence;
      continue;
    }
    for (const line of raw.replace(/([^\n])[ \t]*(旁白\s*[:：])/g, "$1\n$2").split("\n")) {
      const m = line.match(/^\s*旁白\s*[:：]\s*(.*)$/);
      if (m) out.push({ narr: true, text: m[1] });
      else pushSpeech(line);
    }
    if (fences % 2 === 1) inFence = !inFence;
  }
  return out.filter((s) => s.text.trim());
}

/** 角色的一条回复：说的话一个气泡，每段旁白单独一个气泡、套上括号。`id` 挂在第一个气泡上，跳转定位用 */
export const Reply = memo(function Reply({ text, id, out }: { text: string; id?: string; out?: boolean }) {
  const segs = splitNarration(text);
  const dim = out ? " out" : "";
  if (!segs.length) return <div id={id} className={`msg her${dim}`}><Rich text={text} /></div>;
  return (
    <>
      {segs.map((s, k) => {
        const t = s.text.trim();
        return s.narr
          ? <div key={k} id={k ? undefined : id} className={`msg narr${dim}`}>{/^[（(][\s\S]*[）)]$/.test(t) ? t : `（${t}）`}</div>
          : <div key={k} id={k ? undefined : id} className={`msg her${dim}`}><Rich text={s.text} /></div>;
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
          part.trim() && <pre key={i}><code>{part.replace(/\n$/, "")}</code></pre>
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
