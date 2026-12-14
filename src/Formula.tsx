import katex from "katex";
import "katex/dist/katex.min.css";

export default function Formula({ src, display }: { src: string; display: boolean }) {
  const html = katex.renderToString(src, { displayMode: display, throwOnError: false, trust: false, maxSize: 10, maxExpand: 100 });
  return <span className={display ? "math display" : "math"} dangerouslySetInnerHTML={{ __html: html }} />;
}
