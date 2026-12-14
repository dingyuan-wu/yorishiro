import { ReactNode, useEffect, useRef, useState } from "react";
import { api } from "./api";
import { mimeOf, useImage, useInView } from "./Library";

function ToolImageBody({ path, onZoom, onFold }: { path: string; onZoom: (path: string) => void; onFold: () => void }) {
  const ref = useRef<HTMLSpanElement>(null);
  const inView = useInView(ref);
  const url = useImage(path, inView);
  // 还没滚入视口时留一个可观测锚点；图片被删了或挪走了加载失败后就不显示，调用记录里还看得到
  if (!inView) return <span ref={ref} style={{ display: "inline-block", width: 1, height: 1 }} />;
  return url ? (
    <span className="fold">
      <button className="msg-img" aria-label="放大图片" onClick={() => onZoom(path)}>
        <img src={url} alt="生成的图片" />
      </button>
      <button className="unfold" onClick={onFold}>
        收起
      </button>
    </span>
  ) : null;
}

export function ToolImage({ path, onZoom, fold }: { path: string; onZoom: (path: string) => void; fold?: boolean }) {
  // 折叠时不挂载 ToolImageBody，避免对历史原图发起 IPC 预加载
  const [open, setOpen] = useState(!fold);
  useEffect(() => setOpen(!fold), [fold]);
  if (!open)
    return (
      <button className="msg-img folded" onClick={() => setOpen(true)}>
        图片已折叠 · 点开看
      </button>
    );
  return <ToolImageBody path={path} onZoom={onZoom} onFold={() => setOpen(false)} />;
}

/** 图片可以在对话里单独展开、收起。`on` 是设置里的默认值：开着就先折叠，改了设置所有图跟着回到默认。 */
export function Fold({ on, children }: { on?: boolean; children: ReactNode }) {
  const [open, setOpen] = useState(!on);
  useEffect(() => setOpen(!on), [on]);
  if (!open)
    return (
      <button className="msg-img folded" onClick={() => setOpen(true)}>
        图片已折叠 · 点开看
      </button>
    );
  return (
    <span className="fold">
      {children}
      <button className="unfold" onClick={() => setOpen(false)}>
        收起
      </button>
    </span>
  );
}

/** 放大看一张图，点任意位置或按 Esc 关掉。 */
export function Zoom({
  path,
  onClose,
  onAttach,
  onError,
}: {
  path: string;
  onClose: () => void;
  onAttach: (blob: Blob) => void;
  onError: () => void;
}) {
  const url = useImage(path);
  return (
    <div className="zoom" role="dialog" aria-label="图片" onClick={onClose}>
      {url && (
        <>
          <img src={url} alt="生成的图片" />
          {!path.startsWith("data:") && (
            <button
              type="button"
              onClick={async (e) => {
                e.stopPropagation();
                try {
                  const blob = new Blob([await api.toolImage(path)], { type: mimeOf(path) });
                  onClose();
                  onAttach(blob);
                } catch {
                  onError();
                }
              }}
            >
              引用到输入框 · 追问或改图
            </button>
          )}
        </>
      )}
    </div>
  );
}
