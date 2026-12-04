import { Fragment, ReactNode } from "react";

// ponytail: 只认回复里常见的几样（段落、列表、标题、代码、加粗），不是完整的 Markdown。
// 出现表格、链接这些认不出的写法时原样显示；要完整支持时换成一个 Markdown 库。

function inline(s: string): ReactNode[] {
  return s.split(/(`[^`\n]+`|\*\*[^*\n]+\*\*)/).map((p, i) =>
    p.length > 2 && p.startsWith("`") ? <code key={i}>{p.slice(1, -1)}</code>
    : p.length > 4 && p.startsWith("**") ? <strong key={i}>{p.slice(2, -2)}</strong>
    : p,
  );
}

const kind = (line: string) =>
  !line.trim() ? "blank" : /^\s*[-*•]\s+/.test(line) ? "ul" : /^\s*\d+[.)、]\s*/.test(line) ? "ol" : /^#{1,6}\s/.test(line) ? "h" : "p";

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

/** 角色回复的正文。 */
export default function Rich({ text }: { text: string }) {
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
            if (b.kind === "ol") return <ol key={key}>{b.lines.map((l, n) => <li key={n}>{inline(l.replace(/^\s*\d+[.)、]\s*/, ""))}</li>)}</ol>;
            if (b.kind === "h") return <p key={key} className="h">{inline(b.lines[0].replace(/^#+\s+/, ""))}</p>;
            return <p key={key}>{b.lines.map((l, n) => <Fragment key={n}>{n > 0 && <br />}{inline(l)}</Fragment>)}</p>;
          })
        ),
      )}
    </>
  );
}
