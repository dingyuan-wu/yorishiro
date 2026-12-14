import { Dispatch, MutableRefObject, SetStateAction, useEffect, useMemo, useState } from "react";
import { api, BackgroundJob, Message, Role } from "./api";

const jobLabel = (j: { kind: string }) => (j.kind === "image" ? "后台画图" : "帮手");

type Setter<T> = Dispatch<SetStateAction<T>>;
interface Events {
  slugRef: MutableRefObject<string | undefined>;
  rolesRef: MutableRefObject<Role[]>;
  setMessages: Setter<Message[]>;
  setOlder: Setter<Message[]>;
  setOlderResults: Setter<Message[]>;
  setResults: Setter<Message[]>;
  setLibVersion: Setter<number>;
  setUnread: Setter<string[]>;
  flash: (s: string) => void;
}

export function useBackgroundJobs(slug: string | undefined, events: Events) {
  const { slugRef, rolesRef, setMessages, setOlder, setOlderResults, setResults, setLibVersion, setUnread, flash } = events;
  const [jobs, setJobs] = useState<(BackgroundJob & { since: number })[]>([]);
  // 锚定到具体历史消息的进行中后台画图（如「画这一段」或「跳过模型直画」）
  const pendingDrawByMsg = useMemo(() => {
    const map = new Map<number, "waiting" | "running">();
    for (const j of jobs) {
      if (j.role === slug && j.kind === "image" && j.message_id != null && (j.state === "waiting" || j.state === "running")) {
        map.set(j.message_id, j.state);
      }
    }
    return map;
  }, [jobs, slug]);
  // 后台任务：进行中挂进度条；画图完成/失败后原地回挂原消息并留一条可关闭的轻量提醒，不再插入新聊天；帮手任务做完仍由她转述
  useEffect(() => {
    let active = true;
    const patchMessage = (role: string, messageId: number) => {
      api
        .history(role, messageId + 1, undefined, 1)
        .then((hist) => {
          if (!active || slugRef.current !== role) return;
          const updated = hist.find((x) => x.id === messageId);
          if (!updated) return;
          const patch = (cur: Message[]) => cur.map((m) => (m.id === messageId ? updated : m));
          setMessages(patch);
          setOlder(patch);
          setOlderResults(patch);
          setResults(patch);
        })
        .catch(() => {});
    };
    const received = new Set<number>();
    const offJob = api.onBackground((job) => {
      received.add(job.id);
      if (!active) return;
      const on = job.state === "waiting" || job.state === "running";
      const keepDone = job.kind === "image" && (job.state === "done" || job.state === "failed");
      setJobs((l) => {
        const prev = l.find((j) => j.id === job.id);
        const since = prev && prev.state === "running" && job.state === "running" ? prev.since : Date.now();
        return [...l.filter((j) => j.id !== job.id), ...(on || keepDone ? [{ ...job, since }] : [])];
      });
      if (!on && job.kind === "task" && job.message_id && job.role === slugRef.current) patchMessage(job.role, job.message_id);
      if (job.kind === "image" && !on) {
        setLibVersion((v) => v + 1);
        if (job.role === slugRef.current) {
          if (job.message_id) patchMessage(job.role, job.message_id);
        } else if (job.state !== "cancelled") {
          setUnread((u) => (u.includes(job.role) ? u : [...u, job.role]));
          const name = rolesRef.current.find((r) => r.slug === job.role)?.name ?? job.role;
          flash(`${name}的图${job.state === "done" ? "画好了" : "没画成"}：${job.title}`);
        }
        return;
      }
      // 帮手任务做完了提醒一声：结果随后会由她说出来；失败了也要让人知道；主动取消不打扰
      if (!on && job.state !== "cancelled") flash(`${jobLabel(job)}${job.state === "done" ? "做完了" : "没做成"}：${job.title}`);
    });
    void offJob.then(() => api.recoveringImages()).then((rows) => {
      if (!active) return;
      const pending = rows.filter((j) => !received.has(j.id)).map((j) => ({ ...j, since: Date.now() }));
      if (pending.length) setJobs((old) => [...old, ...pending.filter((j) => !old.some((x) => x.id === j.id))]);
    }).catch((e) => { if (active) flash(String(e)); });
    return () => {
      active = false;
      void offJob.then(
        (f) => f(),
        () => {},
      );
    };
  }, [flash, slugRef, rolesRef, setMessages, setOlder, setOlderResults, setResults, setLibVersion, setUnread]);
  return { jobs, setJobs, pendingDrawByMsg };
}

/** 后台任务计时叶组件：独立每秒刷新，避免触发顶层 App 整树重渲染。 */
function Elapsed({ since }: { since: number }) {
  const [sec, setSec] = useState(() => Math.max(0, Math.floor((Date.now() - since) / 1000)));
  useEffect(() => {
    setSec(Math.max(0, Math.floor((Date.now() - since) / 1000)));
    const t = window.setInterval(() => setSec(Math.max(0, Math.floor((Date.now() - since) / 1000))), 1000);
    return () => clearInterval(t);
  }, [since]);
  return (
    <time>
      {Math.floor(sec / 60)}:{String(sec % 60).padStart(2, "0")}
    </time>
  );
}

export function BackgroundJobs({
  slug,
  jobs,
  setJobs,
  handleJump,
  setZoom,
  flash,
}: ReturnType<typeof useBackgroundJobs> & {
  slug?: string;
  handleJump: (id: number) => void;
  setZoom: (path: string) => void;
  flash: Events["flash"];
}) {
  return (
    jobs.some((j) => j.role === slug) && (
      <ul className="jobs" role="status" aria-label="后台任务">
        {jobs
          .filter((j) => j.role === slug)
          .map((j) => (
            <li key={j.id}>
              {j.state === "done" || j.state === "failed" ? (
                <div className={`job-done ${j.state}`}>
                  <i aria-hidden="true" />
                  <b>{j.state === "done" ? "画好了" : "没画成"}</b>
                  <span title={j.error || j.title}>{j.state === "done" ? j.title : j.error || j.title}</span>
                  {j.state === "done" && j.image && (
                    <button type="button" onClick={() => setZoom(j.image!)}>
                      看大图
                    </button>
                  )}
                  {j.message_id != null && (
                    <button
                      type="button"
                      onClick={() => {
                        handleJump(j.message_id!);
                        setJobs((l) => l.filter((x) => x.id !== j.id));
                      }}
                    >
                      跳到原对话
                    </button>
                  )}
                  <button
                    type="button"
                    className="job-x"
                    aria-label="关闭提醒"
                    title="关闭提醒"
                    onClick={() => setJobs((l) => l.filter((x) => x.id !== j.id))}
                  >
                    ×
                  </button>
                </div>
              ) : (
                <details>
                  <summary title="点开看全部参数">
                    <i aria-hidden="true" />
                    <b>
                      {jobLabel(j)}
                      {j.state === "waiting" ? "等你确认" : `正在${j.kind === "image" ? "画" : "办"}`}
                    </b>
                    <span>{j.title}</span>
                    {j.state !== "waiting" && <Elapsed since={j.since} />}
                  </summary>
                  {j.state === "running" && (
                    <div className="job-actions">
                      <button
                        type="button"
                        className="job-cancel"
                        aria-describedby={`cancel-note-${j.id}`}
                        onClick={() => api.cancelJob(j.id).catch((e) => flash(String(e)))}
                      >
                        <svg aria-hidden="true" width="14" height="14" viewBox="0 0 16 16">
                          <path d="M3 3l10 10M13 3L3 13" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
                        </svg>
                        取消等待
                      </button>
                      <small id={`cancel-note-${j.id}`}>已提交的任务可能继续执行并计费</small>
                    </div>
                  )}
                  <pre>{j.detail}</pre>
                </details>
              )}
            </li>
          ))}
      </ul>
    )
  );
}
