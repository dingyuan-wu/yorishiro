import { Fragment, memo, useEffect, useMemo, useRef, useState } from "react";
import { ContextUsage, FailedTask, Message, ToolRecord } from "./api";
import { CopyText, Reply } from "./Rich";
import { ToolImage } from "./Images";

const TOOL_NAMES: Record<string, string> = {
  plan: "列计划",
  write_document: "存文档",
  schedule_add: "定时间",
  schedule_list: "看定时任务",
  schedule_cancel: "取消定时任务",
  calendar_events: "看日历",
  calendar_add: "加日程",
  todo_list: "看提醒事项",
  todo_add: "加提醒事项",
  feishu_chats: "看飞书会话",
  feishu_messages: "看飞书消息",
  feishu_search: "搜飞书消息",
  delegate: "派给帮手",
  skill: "看技能",
  memory_read: "翻记忆",
  memory_write: "记下来",
  list_dir: "列目录",
  read_file: "读文件",
  write_file: "写文件",
  open: "打开",
  run_shell: "执行命令",
  web_search: "搜索",
  fetch_url: "抓网页",
  generate_image: "画图",
};
// 外面接进来的工具叫 mcp_服务_工具，显示成「服务 · 工具」
export const toolName = (name: string) => TOOL_NAMES[name] ?? name.replace(/^mcp_([^_]+)_(.+)$/, "用 $1 · $2");
export type ParsedFailedStep = FailedTask & { stepIndex: number; resolved?: string };
const STATUS = { ok: "完成", error: "出错", cancelled: "已取消" };

const IMAGE_TASK_RE =
  /\b(draw|redraw|paint|sketch|picture|photo|photos|image|images|portrait|film still|macro shot|close-up)\b|画图|画一张|出图|生图|照片|特写/i;
export const isImageTask = (t: Pick<FailedTask, "her" | "task">) => t.her || IMAGE_TASK_RE.test(t.task);
/** 去掉旁白回复正文里残留的 [旁白] / 【旁白】 前缀（上方已有统一「旁白 · 角色无感」标签，保留用于场景排版的「旁白：」） */
export const stripNarratorTag = (text: string) => text.replace(/^(?:\s*(?:\[旁白(?:回复)?\]|【旁白(?:回复)?】)[:：\s]*)+/, "");

/** 拆出结尾的 `\n[已处理：...]` 持久化状态标记 */
function splitResolvedFooter(text: string): { body: string; resolved?: string } {
  const m = text.trimEnd().match(/([\s\S]*?)\n\[已处理：([^\n]+)\]$/);
  return m ? { body: m[1].trim(), resolved: m[2].trim() } : { body: text.trim() };
}

/** 从历史消息的 `steps` 文本里解析出「调了 0 次工具」的失败步骤，保留它在 steps 里的真实索引与已处理状态 */
function parseFailedSteps(steps: string): ParsedFailedStep[] {
  if (!steps || !steps.includes("调了 0 次工具")) return [];
  const out: ParsedFailedStep[] = [];
  const blocks = steps.split(/\n\n(?=\d+\.\s+交给)/);
  blocks.forEach((rawBlock, stepIndex) => {
    const { body, resolved } = splitResolvedFooter(rawBlock);
    const m = body.match(/^\d+\.\s+交给(.+?)，调了 0 次工具\n(?:引用消息：([^\n]*)\n)?任务：([\s\S]*?)\n结果：([\s\S]*)$/);
    if (!m) return;
    const [, who, refStr = "", taskRaw, reasonRaw] = m;
    const refs = [...refStr.matchAll(/#(\d+)/g)].map((x) => Number(x[1]));
    const task = taskRaw.trim();
    const reason = reasonRaw.trim() || "办事模型未调用任何工具";
    out.push({ task, who: who.trim(), reason, her: IMAGE_TASK_RE.test(task), private: true, refs, stepIndex, resolved });
  });
  return out;
}

export const day = (unix: number) => new Date(unix * 1000).toLocaleDateString("zh-CN", { year: "numeric", month: "long", day: "numeric" });
/** 单条历史消息，memo 化避免输入草稿或流式输出时整列重渲染（含 KaTeX）。 */
export const MessageItem = memo(function MessageItem({
  m,
  onEdit,
  onRegenerate,
  showDay,
  isLast,
  roleName,
  busy,
  drawing,
  drawDisabled,
  pendingDraw,
  foldImages,
  onZoom,
  onToggleContext,
  onOpenFailed,
  onRetryImage,
  onDrawMessage,
  onDraft,
}: {
  m: Message;
  onEdit: (m: Message) => void;
  onRegenerate?: (m: Message) => void;
  showDay: boolean;
  isLast: boolean;
  roleName: string;
  busy: boolean;
  drawing: boolean;
  drawDisabled: boolean;
  pendingDraw?: "waiting" | "running";
  foldImages?: boolean;
  onZoom: (path: string) => void;
  onToggleContext: (m: Message) => void;
  onOpenFailed: (messageId: number, fs: ParsedFailedStep, narrator?: boolean) => void;
  onRetryImage: (messageId: number, toolIndex: number, t: ToolRecord) => void;
  onDrawMessage: (messageId: number) => void;
  onDraft: (messageId: number, prompt: string, withMe: boolean) => void;
}) {
  const failedSteps = useMemo(() => (m.sender === "assistant" ? parseFailedSteps(m.steps) : []), [m.sender, m.steps]);
  const isNarrator = m.channel === "narrator";
  const [withRole, setWithRole] = useState(false);
  const drafts = useMemo(() => isNarrator && m.sender === "assistant" && m.id > 0
    ? Array.from(m.content.matchAll(/^```image-prompt[ \t]*\r?\n([\s\S]*?)^```[ \t]*\r?$/gm), (match) => match[1].trim()).filter(Boolean)
    : [], [isNarrator, m.sender, m.id, m.content]);
  return (
    <Fragment>
      {showDay && <div className="day">{day(m.created_at)}</div>}
      {m.sender === "user" ? (
        <>
          {m.images.length > 0 && (
            <div id={`m${m.id}`} className="sent-imgs">
              {m.images.map((p, idx) => (
                <ToolImage key={`${m.id}-${idx}`} path={p} onZoom={onZoom} fold={foldImages} />
              ))}
            </div>
          )}
          {m.content && (
            <div className={isNarrator ? "msg me to-narr" : "msg me"}>
              {isNarrator && <span className="to-tag">@旁白</span>}
              {m.content}
              <CopyText text={m.content} />
              <button type="button" className="unlike" onClick={() => onEdit(m)}>
                编辑重发
              </button>
            </div>
          )}
          <Tools messageId={m.id} tools={m.tools} onZoom={onZoom} fold={foldImages} onRetryImage={onRetryImage} />
        </>
      ) : (
        <div
          className={[
            "turn",
            isLast ? "last" : "",
            isNarrator ? "narr-turn" : "",
            isNarrator && m.in_context ? "synced" : "",
            drawing ? "drawing" : "",
          ]
            .filter(Boolean)
            .join(" ")}
          title={m.model ? `模型：${m.model}` : undefined}
        >
          {isNarrator && (
            <div className="narr-tag">
              <i aria-hidden="true" />
              旁白 · {m.in_context ? `已同步给${roleName}` : `${roleName}无感`}
            </div>
          )}
          {m.thinking && <Thought text={m.thinking} />}
          <Reply text={isNarrator ? stripNarratorTag(m.content) : m.content} id={`m${m.id}`} out={!isNarrator && !m.in_context} />
          {drafts.length > 0 && (
            <div className="draft-actions">
              <label><input type="checkbox" checked={withRole} onChange={(e) => setWithRole(e.currentTarget.checked)} /> 使用角色参考图</label>
              {drafts.map((prompt, i) => (
                <button key={i} type="button" disabled={busy || !!pendingDraw} onClick={() => onDraft(m.id, prompt, withRole)}>
                  编辑并确认出图 {drafts.length > 1 ? i + 1 : ""}
                </button>
              ))}
            </div>
          )}
          {failedSteps.map((fs) =>
            fs.resolved ? (
              <div key={fs.stepIndex} className="fail-strip resolved" role="status">
                <i aria-hidden="true" />
                <span>
                  <b>{fs.resolved}</b>（原 {fs.who} 未执行）
                </span>
                <button type="button" onClick={() => onOpenFailed(m.id, fs, isNarrator)}>
                  再次重试
                </button>
              </div>
            ) : (
              <div key={fs.stepIndex} className="fail-strip" role="status">
                <i aria-hidden="true" />
                <span>
                  <b>任务未执行</b>（{fs.who} · 0 次工具）：{fs.reason.length > 140 ? `${fs.reason.slice(0, 140)}…` : fs.reason}
                </span>
                <button type="button" onClick={() => onOpenFailed(m.id, fs, isNarrator)}>
                  查看并重试
                </button>
              </div>
            ),
          )}
          <Tools messageId={m.id} tools={m.tools} onZoom={onZoom} fold={foldImages} onRetryImage={onRetryImage} />
          {pendingDraw && (
            <div className="img-pending" role="status">
              <i aria-hidden="true" />
              <span>{pendingDraw === "waiting" ? "已发画图确认卡片，确认后图片会显示在这里" : "后台画图中，完成后会直接显示在这里…"}</span>
            </div>
          )}
          {m.steps && <Thought text={m.steps} label="编排过程" />}
          <div className="turn-acts">
            {m.content && <CopyText text={m.content} />}
            {onRegenerate && (
              <button type="button" className="unlike" disabled={busy} onClick={() => onRegenerate(m)}>
                重新生成
              </button>
            )}
            {!isNarrator && (
              <button type="button" className="unlike act-draw" disabled={drawDisabled} onClick={() => onDrawMessage(m.id)}>
                {drawing ? "构思画面中…" : "画这一段"}
              </button>
            )}
            <button type="button" className="unlike" disabled={busy} onClick={() => onToggleContext(m)}>
              {isNarrator
                ? m.in_context
                  ? "已同步进剧情 · 撤销"
                  : "同步进剧情"
                : m.in_context
                  ? `这句不像${roleName}`
                  : "已标记，不再发给模型 · 撤销"}
            </button>
          </div>
        </div>
      )}
    </Fragment>
  );
});

const CONTEXT_COLORS = ["var(--ink)", "#C7791A", "#1F3FE0", "#0A7D4B", "#B5179E", "#9A9A94", "var(--red)"];
const tokens = (n: number) => (n >= 1000 ? `${(n / 1000).toFixed(1)}k` : String(n));

/** 侧栏里的上下文组成：下一次发给模型的内容由哪几部分构成、各占多少。 */
export function Context({ usage, busy, onCompact }: { usage: ContextUsage; busy: boolean; onCompact: () => void }) {
  const total = usage.parts.reduce((n, p) => n + p[1], 0) || 1;
  const limit = Math.max(1, usage.limit);
  const lastPart = usage.parts[usage.parts.length - 1];
  const history = lastPart ? lastPart[1] : 0;
  const pct = (n: number) => `${Math.round((n / total) * 100)}%`;
  return (
    <section className="ctx" aria-label="上下文">
      <header>
        <span>CONTEXT</span>
        <b>
          ≈ {tokens(total)} / {tokens(usage.limit)}
        </b>
        <button
          disabled={busy || !usage.compactable}
          title={usage.compactable ? `把较早的 ${usage.compactable} 条并进摘要，只留最近几条原文` : "只剩最近几条，没有可以压缩的"}
          onClick={onCompact}
        >
          压缩
        </button>
      </header>
      {/* 条的总长是上限，没用到的部分留空，一眼看得出离上限还有多远 */}
      <div
        className="usage"
        role="img"
        aria-label={`用了上限的 ${Math.round((total / limit) * 100)}%。${usage.parts.map(([name, n]) => `${name} ${pct(n)}`).join("，")}`}
      >
        {usage.parts.map(
          ([name, n], i) => n > 0 && <i key={name} style={{ flexGrow: n, background: CONTEXT_COLORS[i % CONTEXT_COLORS.length] }} />,
        )}
        {total < limit && <i style={{ flexGrow: limit - total, background: "none" }} />}
      </div>
      <ul>
        {usage.parts.map(([name, n], i) => (
          <li key={name}>
            <i style={{ background: CONTEXT_COLORS[i % CONTEXT_COLORS.length] }} />
            <span>{name}</span>
            <span>{tokens(n)}</span>
            <b>{pct(n)}</b>
          </li>
        ))}
      </ul>
      <p>
        历史 {tokens(history)} / {tokens(usage.budget)}
        {usage.in_window < usage.messages
          ? `，${usage.messages} 条里最近 ${usage.in_window} 条是原文，更早的靠摘要`
          : `，${usage.messages} 条都是原文`}
      </p>
    </section>
  );
}

/** 思考过程。生成中展开着、跟着滚到最新；生成完收起来，点一下再看。 */
export function Thought({ text, live, label = "思考过程" }: { text: string; live?: boolean; label?: string }) {
  const box = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (live) box.current?.scrollTo(0, box.current.scrollHeight);
  }, [text, live]);
  return (
    <details className="thought" open={live || undefined}>
      <summary>{live ? "思考中…" : label}</summary>
      <div ref={box}>{text}</div>
    </details>
  );
}

/** 一条回复下面：生成的图片、显式暴露的工具失败条，和默认收起的工具调用记录。 */
function Tools({
  messageId,
  tools,
  onZoom,
  fold,
  onRetryImage,
}: {
  messageId: number;
  tools: ToolRecord[];
  onZoom: (path: string) => void;
  fold?: boolean;
  onRetryImage: (messageId: number, toolIndex: number, t: ToolRecord) => void;
}) {
  if (!tools.length) return null;
  const errors = tools.map((t, idx) => ({ t, idx })).filter(({ t }) => t.status === "error");
  const pendingImages = tools.filter(
    (t) =>
      t.name === "generate_image" &&
      !t.image &&
      t.status === "ok" &&
      !t.result.includes("[Finished later:") &&
      (t.result.startsWith("Sent to the user for confirmation") || t.result.startsWith("Started in the background")),
  );
  return (
    <>
      {tools.map((t, i) => t.image && <ToolImage key={i} path={t.image} onZoom={onZoom} fold={fold} />)}
      {pendingImages.map((t, i) => (
        <div key={`pending-${i}`} className="img-pending" role="status">
          <i aria-hidden="true" />
          <span>{t.result.startsWith("Sent to") ? "已发画图确认卡片，确认后图片会显示在这里" : "后台画图中，完成后会直接显示在这里…"}</span>
        </div>
      ))}
      {errors.map(({ t, idx }) => {
        const { body, resolved } = splitResolvedFooter(t.result);
        return resolved ? (
          <div key={`err-${idx}`} className="fail-strip resolved" role="status">
            <i aria-hidden="true" />
            <span>
              <b>{resolved}</b>（原{toolName(t.name)}失败：{body.length > 100 ? `${body.slice(0, 100)}…` : body}）
            </span>
            {t.name === "generate_image" && !body.includes("结果未知") && (
              <button type="button" onClick={() => onRetryImage(messageId, idx, t)}>
                再次画图
              </button>
            )}
          </div>
        ) : (
          <div key={`err-${idx}`} className="fail-strip" role="status">
            <i aria-hidden="true" />
            <span>
              <b>{toolName(t.name)}失败</b>：{body.length > 160 ? `${body.slice(0, 160)}…` : body}
            </span>
            {t.name === "generate_image" && !body.includes("结果未知") && (
              <button type="button" onClick={() => onRetryImage(messageId, idx, t)}>
                {body.startsWith("云端任务可继续查询") ? "继续查询" : "重新画图"}
              </button>
            )}
          </div>
        );
      })}
      <details className="tools">
        <summary>调用了 {tools.length} 次工具</summary>
        <ul>
          {tools.map((t, i) => (
            <li key={i} className={t.status}>
              <b>{toolName(t.name)}</b> {STATUS[t.status]}
              {t.confirmed ? " · 你确认过" : t.name === "run_shell" && t.status !== "cancelled" ? " · 免确认" : ""}
              <code>{t.args}</code>
              {t.status === "error" && <span>{t.result}</span>}
            </li>
          ))}
        </ul>
      </details>
    </>
  );
}
