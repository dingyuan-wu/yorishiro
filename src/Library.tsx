import { memo, RefObject, useEffect, useRef, useState } from "react";
import { api, LibraryItem } from "./api";

type ImageCacheEntry = { url?: string; promise?: Promise<string>; refs: number };
const imageCache = new Map<string, ImageCacheEntry>();

export function mimeOf(path: string): string {
  const ext = path.slice(path.lastIndexOf(".") + 1).toLowerCase();
  if (ext === "jpg" || ext === "jpeg") return "image/jpeg";
  if (ext === "webp") return "image/webp";
  if (ext === "gif") return "image/gif";
  return "image/png";
}

/** 元素接近可视区后再触发加载（滚过一次就保持已激活，不反复重读）。 */
export function useInView(ref: RefObject<Element | null>, enabled = true) {
  const [seen, setSeen] = useState(false);
  useEffect(() => {
    if (!enabled || seen) return;
    const el = ref.current;
    if (!el || typeof IntersectionObserver === "undefined") {
      setSeen(true);
      return;
    }
    const ob = new IntersectionObserver(
      (entries) => {
        if (entries.some((e) => e.isIntersecting)) {
          setSeen(true);
          ob.disconnect();
        }
      },
      { rootMargin: "300px" },
    );
    ob.observe(el);
    return () => ob.disconnect();
  }, [ref, enabled, seen]);
  return seen;
}

/** 读数据目录里的一张图，给出可以放进 <img> 的地址。带引用计数共享缓存与取消守卫，不泄漏 Blob URL。 */
export function useImage(path: string, enabled = true) {
  const [url, setUrl] = useState<string | undefined>(() =>
    !enabled || !path ? undefined : path.startsWith("data:") ? path : imageCache.get(path)?.url,
  );
  useEffect(() => {
    // 刚粘贴进来、还没存盘的图片本身就是可以直接用的地址
    if (!enabled || !path) {
      setUrl(undefined);
      return;
    }
    if (path.startsWith("data:")) {
      setUrl(path);
      return;
    }
    let active = true;
    let entry = imageCache.get(path);
    if (!entry) {
      entry = { refs: 0 };
      imageCache.set(path, entry);
    }
    entry.refs += 1;
    if (entry.url) {
      setUrl(entry.url);
    } else {
      setUrl(undefined);
      let promise = entry.promise;
      if (!promise) {
        const current = entry;
        promise = api.toolImage(path).then(
          (bytes) => {
            const made = URL.createObjectURL(new Blob([bytes], { type: mimeOf(path) }));
            if (current.refs <= 0) {
              URL.revokeObjectURL(made);
              if (imageCache.get(path) === current) imageCache.delete(path);
              return "";
            }
            current.url = made;
            current.promise = undefined;
            return made;
          },
          (err) => {
            current.promise = undefined;
            if (imageCache.get(path) === current) imageCache.delete(path);
            throw err;
          },
        );
        current.promise = promise;
      }
      promise.then(
        (made) => {
          if (active && made) setUrl(made);
        },
        () => {
          if (active) setUrl(undefined);
        },
      );
    }
    return () => {
      active = false;
      entry!.refs -= 1;
      if (entry!.refs <= 0) {
        if (entry!.url) {
          URL.revokeObjectURL(entry!.url);
          entry!.url = undefined;
          if (imageCache.get(path) === entry) imageCache.delete(path);
        } else if (!entry!.promise && imageCache.get(path) === entry) {
          imageCache.delete(path);
        }
      }
    };
  }, [path, enabled]);
  return url;
}

const KINDS = [["all", "全部"], ["page", "页面"], ["media", "媒体"], ["file", "文件"]] as const;

/** 这周一零点，unix 秒 */
function weekStart() {
  const d = new Date();
  d.setHours(0, 0, 0, 0);
  d.setDate(d.getDate() - ((d.getDay() + 6) % 7));
  return d.getTime() / 1000;
}

function MediaThumb({ path }: { path: string }) {
  const ref = useRef<HTMLSpanElement>(null);
  const inView = useInView(ref);
  const url = useImage(path, inView);
  return <span ref={ref} style={{ display: "grid", placeItems: "center", width: "100%", height: "100%" }}>{url ? <img src={url} alt="" /> : <Thumb kind="media" />}</span>;
}

function Thumb({ kind }: { kind: LibraryItem["kind"] }) {
  const item = { kind };
  return (
    <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="1.8" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
      {item.kind === "page" ? (
        <><circle cx="12" cy="12" r="9" /><path d="M3 12h18M12 3c3 3.2 3 14.8 0 18M12 3c-3 3.2-3 14.8 0 18" /></>
      ) : item.kind === "media" ? (
        <><rect x="3" y="4" width="18" height="16" rx="3" /><path d="M3 16l5-5 4 4 3-3 6 6" /></>
      ) : (
        <><path d="M6 3h8l4 4v14H6z" /><path d="M9 12h6M9 16h6" /></>
      )}
    </svg>
  );
}

interface Props {
  role?: string;
  open: boolean;
  /** 变了就重新读一次（一轮对话结束后） */
  version: number;
  /** 放大看一张图 */
  onZoom: (path: string) => void;
  /** 回到产出它的那条回复 */
  onJump: (messageId: number) => void;
  toast: (text: string) => void;
}

/** 资料库：这个角色的对话里画的图、写的文件、看过的网页。 */
const Library = memo(function Library({ role, open, version, onZoom, onJump, toast }: Props) {
  const [items, setItems] = useState<LibraryItem[]>([]);
  const [kind, setKind] = useState<(typeof KINDS)[number][0]>("all");
  const [query, setQuery] = useState("");
  useEffect(() => {
    setItems([]);
  }, [role]);
  useEffect(() => {
    if (!open || !role) return;
    let active = true;
    api.library(role).then((list) => active && setItems(list)).catch((e) => active && toast(String(e)));
    return () => {
      active = false;
    };
  }, [open, role, version, toast]);
  if (!open) return null;

  const q = query.trim().toLowerCase();
  const shown = items.filter((i) => (kind === "all" || i.kind === kind) && (!q || `${i.title} ${i.target}`.toLowerCase().includes(q)));
  const since = weekStart();
  const groups = [["本周", shown.filter((i) => i.created_at >= since)], ["更早", shown.filter((i) => i.created_at < since)]] as const;

  return (
    <section className="lib" role="tabpanel" aria-label="资料库">
      <input className="lib-q" type="search" placeholder="搜索" aria-label="搜索资料库" value={query} onChange={(e) => setQuery(e.target.value)} />
      <div className="lib-kinds">
        {KINDS.map(([k, label]) => <button key={k} aria-pressed={kind === k} onClick={() => setKind(k)}>{label}</button>)}
      </div>
      <div className="lib-list scroll">
        {shown.length === 0 && <p className="lib-empty">{items.length ? "没有符合的" : "还没有东西。她画的图、写的文件、看过的网页会出现在这里"}</p>}
        {groups.map(([label, list]) => list.length > 0 && (
          <section key={label}>
            <h3>{label}</h3>
            <ul>
              {list.map((i) => (
                <li key={i.target}>
                  <button
                    className="lib-item"
                    title={i.target}
                    onClick={() => (i.kind === "media" ? onZoom(i.target) : api.openLibraryItem(role!, i.target).catch((e) => toast(String(e))))}
                  >
                    <span className="lib-thumb">{i.kind === "media" ? <MediaThumb path={i.target} /> : <Thumb kind={i.kind} />}</span>
                    <span>{i.title || i.target}</span>
                  </button>
                  {/* 不知道出自哪条回复的（直接放进文件夹的）没有这个按钮 */}
                  {i.message_id > 0 && <button className="lib-jump" title="回到对话里的位置" aria-label="回到对话里的位置" onClick={() => onJump(i.message_id)}>
                    <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.2" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true"><path d="M21 12a8 8 0 0 1-8 8H4l2.5-3A8 8 0 1 1 21 12z" /></svg>
                  </button>}
                </li>
              ))}
            </ul>
          </section>
        ))}
      </div>
    </section>
  );
});

export default Library;
