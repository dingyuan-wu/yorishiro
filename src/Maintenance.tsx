import { useEffect, useState } from "react";
import { api, Maintenance } from "./api";

const titles = { memory: "记忆整理", day: "每日日程", compact: "手动压缩" };
const stages = {
  waiting: "等待模型",
  generating: "正在生成",
  saving: "正在保存",
  done: "已完成",
  paused: "已暂停，空闲时将重新尝试",
  partial: "部分完成，可再次压缩",
  failed: "未完成，请查看错误日志",
};

function running(stage: Maintenance["stage"]) {
  return stage === "waiting" || stage === "generating" || stage === "saving";
}

export function useMaintenance(slug?: string) {
  const [state, setState] = useState<Maintenance>();
  useEffect(() => {
    setState(undefined);
    if (!slug) return;
    let active = true;
    let received = false;
    const listener = api.onMaintenance((next) => {
      if (!active || next.role !== slug) return;
      received = true;
      setState(next);
    });
    // 先监听再读取，避免窗口重载或切换角色时旧快照覆盖完成事件。
    listener.then(async () => {
      if (!active || received) return;
      const current = await api.maintenance(slug);
      if (active && !received && current) setState(current);
    }).catch(console.error);
    return () => {
      active = false;
      void listener.then((off) => off()).catch(console.error);
    };
  }, [slug]);
  useEffect(() => {
    if (!state || running(state.stage)) return;
    const timer = window.setTimeout(() => setState(undefined), state.stage === "done" ? 4000 : 10000);
    return () => clearTimeout(timer);
  }, [state]);
  const current = state?.role === slug ? state : undefined;
  return { current, active: !!current && running(current.stage) };
}

export function MaintenanceStatus({ state }: { state: Maintenance }) {
  const active = running(state.stage);
  const [now, setNow] = useState(Date.now);
  useEffect(() => {
    if (!active) return;
    const timer = window.setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [active]);
  const seconds = Math.max(0, Math.floor((now - state.started) / 1000));
  const compact = state.kind === "compact";
  return (
    <section className="maintenance" data-stage={state.stage} aria-label="整理进度">
      <div role="status">
        <strong>{titles[state.kind]}</strong>
        <span>{stages[state.stage]}</span>
        {compact && <span>已处理 {state.done} / {state.total} 条</span>}
        {state.kind === "memory" && <span>本批 {state.batch} 条</span>}
        {active && <span>{compact ? "压缩期间请稍候" : "可继续聊天"}</span>}
      </div>
      {active && <time>{Math.floor(seconds / 60)}分{seconds % 60}秒</time>}
      {active && <progress aria-label={titles[state.kind]} max={compact ? state.total : 1} value={compact && state.done > 0 ? state.done : undefined} />}
    </section>
  );
}
