import { useCallback, useEffect, useRef, useState } from "react";
import { api, Config, ConfigPatch, McpServer } from "./api";
import { useArmed } from "./RoleEditor";
import { Switch, Row } from "./SettingFields";

/** 「一行一个」的文本和键值对之间互转。sep 是键和值之间的分隔符 */
const toLines = (o: Record<string, string> | undefined, sep: string) => Object.entries(o ?? {}).map(([k, v]) => `${k}${sep}${v}`).join("\n");
const fromLines = (text: string, sep: string) =>
  Object.fromEntries(text.split("\n").map((l) => l.split(sep)).filter((p) => p.length > 1 && p[0].trim()).map(([k, ...v]) => [k.trim(), v.join(sep).trim()]));

/** 正在编辑的一个服务。命令、请求头、环境变量在表单里是多行文本，保存时再拆开 */
interface McpDraft {
  tools: string[];
  name: string;
  kind: "url" | "command";
  url: string;
  command: string;
  headers: string;
  env: string;
}
const toDraft = (v?: McpServer): McpDraft => ({
  tools: v?.tools ?? [],
  name: v?.name ?? "",
  kind: v?.command?.length ? "command" : "url",
  url: v?.url ?? "",
  command: (v?.command ?? []).join("\n"),
  headers: toLines(v?.headers, ": "),
  env: toLines(v?.env, "="),
});
/** base 是保存过的那份：界面上不改的字段（是否停用）原样带回去 */
const fromDraft = (d: McpDraft, base?: McpServer): McpServer => ({
  ...base,
  tools: d.tools,
  name: d.name.trim(),
  url: d.kind === "url" ? d.url.trim() : "",
  command: d.kind === "command" ? d.command.split("\n").map((l) => l.trim()).filter(Boolean) : [],
  headers: d.kind === "url" ? fromLines(d.headers, ":") : {},
  env: d.kind === "command" ? fromLines(d.env, "=") : {},
});

/** 外部工具服务（MCP）：加、改、删、开关、试连。 */
export function McpPane({ cfg, save, fail, active }: { cfg: Config; save: (p: ConfigPatch) => Promise<boolean>; fail: (e: unknown) => void; active: boolean }) {
  const servers = cfg.mcp ?? [];
  const [status, setStatus] = useState<Awaited<ReturnType<typeof api.mcpStatus>>>([]);
  const [connecting, setConnecting] = useState(false);
  /** 正在编辑第几个；servers.length 表示正在加一个新的 */
  const [open, setOpen] = useState<number | null>(null);
  const [available, setAvailable] = useState<string[]>([]);
  const testSeq = useRef(0);
  const [draft, setDraft] = useState<McpDraft>(toDraft());
  const [test, setTest] = useState<{ state: "idle" | "busy" | "ok" | "fail"; text: string }>({ state: "idle", text: "还没测过" });
  const [armed, arm] = useArmed();

  const refresh = useCallback((again: boolean) => {
    setConnecting(true);
    api.mcpStatus(again).then(setStatus).catch(fail).finally(() => setConnecting(false));
  }, [fail]);
  // 配置变了（保存、开关、删除）或重新打开设置就重新看一遍状态
  const serversKey = JSON.stringify(servers);
  useEffect(() => {
    if (!active) return;
    let live = true;
    setConnecting(true);
    api.mcpStatus(false).then((s) => live && setStatus(s)).catch((e) => live && fail(e)).finally(() => live && setConnecting(false));
    return () => {
      live = false;
    };
  }, [active, serversKey, fail]);

  const edit = (i: number | null) => {
    setOpen(i);
    ++testSeq.current;
    setAvailable([]);
    setDraft(toDraft(i === null ? undefined : servers[i]));
    setTest({ state: "idle", text: "还没测过" });
  };
  const set = (patch: Partial<McpDraft>) => {
    if (!patch.tools) {
      ++testSeq.current;
      setAvailable([]);
      setTest({ state: "idle", text: "还没测过" });
    }
    setDraft({ ...draft, ...patch });
  };
  const commit = () => {
    const next = [...servers];
    next[open!] = fromDraft(draft, servers[open!]);
    // 没存成（比如名字不合规）就留着表单，填的东西不丢
    return save({ mcp: next }).then((ok) => ok && setOpen(null));
  };
  async function runTest() {
    const seq = ++testSeq.current;
    setTest({ state: "busy", text: "连接中…" });
    try {
      const tools = await api.testMcp(fromDraft(draft));
      if (seq !== testSeq.current) return;
      setAvailable(tools);
      setTest({ state: "ok", text: `连上了，${tools.length} 个工具：${tools.slice(0, 6).join("、")}${tools.length > 6 ? " 等" : ""}` });
    } catch (e) {
      if (seq === testSeq.current) setTest({ state: "fail", text: String(e) });
    }
  }

  const form = (
    <div className="stack model-edit">
      <div className="two">
        <div className="field">
          <label htmlFor="x-name">名字</label>
          <div className="in"><input id="x-name" value={draft.name} placeholder="小写字母、数字、连字符，比如 notion" onChange={(e) => set({ name: e.target.value })} spellCheck={false} /></div>
        </div>
        <div className="field">
          <label>连接方式</label>
          <div className="seg">
            <button type="button" aria-pressed={draft.kind === "url"} onClick={() => set({ kind: "url" })}>网址</button>
            <button type="button" aria-pressed={draft.kind === "command"} onClick={() => set({ kind: "command" })}>本机命令</button>
          </div>
        </div>
      </div>
      {draft.kind === "url" ? (
        <>
          <div className="field">
            <label htmlFor="x-url">网址</label>
            <div className="in"><input id="x-url" value={draft.url} placeholder="https://…/mcp" onChange={(e) => set({ url: e.target.value })} spellCheck={false} /></div>
          </div>
          <div className="field">
            <label htmlFor="x-headers">请求头（放密钥用，可以不填）</label>
            <textarea id="x-headers" className="lines" rows={2} value={draft.headers} placeholder={"一行一个，比如\nAuthorization: Bearer xxx"} onChange={(e) => set({ headers: e.target.value })} spellCheck={false} />
          </div>
        </>
      ) : (
        <>
          <div className="field">
            <label htmlFor="x-command">命令和参数</label>
            <textarea id="x-command" className="lines" rows={4} value={draft.command} placeholder={"一行一个，第一行是程序。比如\nnpx\n-y\n@modelcontextprotocol/server-filesystem\n/Users/你/Documents"} onChange={(e) => set({ command: e.target.value })} spellCheck={false} />
          </div>
          <div className="field">
            <label htmlFor="x-env">环境变量（可以不填）</label>
            <textarea id="x-env" className="lines" rows={2} value={draft.env} placeholder={"一行一个，比如\nAPI_KEY=xxx"} onChange={(e) => set({ env: e.target.value })} spellCheck={false} />
          </div>
        </>
      )}
      <fieldset className="field">
        <legend>允许使用的工具</legend>
        <small>测试连接可列出全部工具。未设置清单时允许全部工具，包括服务后续新增的工具。</small>
        <label><input type="checkbox" checked={!draft.tools.length}
          disabled={!available.length && !draft.tools.length}
          onChange={(e) => set({ tools: e.target.checked ? [] : available })} /> 允许全部（含未来新增）</label>
        {[...new Set([...available, ...draft.tools])].map((name) => (
          <label key={name}><input type="checkbox" checked={draft.tools.includes(name)}
            disabled={draft.tools.length === 1 && draft.tools[0] === name}
            onChange={(e) => set({ tools: e.target.checked ? [...draft.tools, name] : draft.tools.filter((t) => t !== name) })} /> {name}</label>
        ))}
      </fieldset>
      <div className="model-acts">
        <span className="test-out">
          {test.state !== "idle" && <i className={test.state === "busy" ? "led on" : "led"} style={test.state === "ok" ? { background: "var(--ink)" } : undefined} />}{" "}
          {test.text}
        </span>
        <button className="btn" disabled={test.state === "busy"} onClick={runTest}>测试连接</button>
        <button className="btn pri" disabled={!draft.name.trim()} onClick={commit}>保存</button>
      </div>
    </div>
  );

  return (
    <section className="pane">
      <header>
        <h2 className="h">TOOLS+</h2>
        <p>接入外部的工具服务（MCP）。接上之后，那个服务的工具她就能用。服务没有声明只读的工具，第一次用会先问你。</p>
      </header>
      <ul className="roles">
        {servers.map((v, i) => {
          const st = status.find((x) => x.name === v.name);
          const state = v.disabled ? "已停用" : connecting && !st ? "连接中…" : st?.error ? `连不上：${st.error}` : st ? `${st.tools.length} 个工具` : "";
          return (
            <li key={v.name} className="model">
              <div className="model-row">
                <span className="av">{v.name.slice(0, 1).toUpperCase()}</span>
                <div>
                  <b>{v.name}</b>
                  <small style={st?.error && !v.disabled ? { color: "var(--red)" } : undefined} title={st?.tools.join("、")}>
                    {v.command?.length ? v.command.join(" ") : v.url} · {state}
                  </small>
                </div>
                <Switch on={!v.disabled} label={`启用 ${v.name}`} onChange={(on) => save({ mcp: servers.map((x, k) => (k === i ? { ...x, disabled: !on } : x)) })} />
                <button className="btn" onClick={() => edit(open === i ? null : i)}>{open === i ? "收起" : "编辑"}</button>
                <button className={armed === `x${i}` ? "btn warn" : "btn"} onClick={() => arm(`x${i}`, () => save({ mcp: servers.filter((_, k) => k !== i) }).then((ok) => ok && setOpen(null)))}>
                  {armed === `x${i}` ? "确认删除" : "删除"}
                </button>
              </div>
              {open === i && form}
            </li>
          );
        })}
        {open === servers.length && (
          <li className="model">
            <div className="model-row"><span className="av">+</span><div><b>{draft.name || "新服务"}</b><small>还没保存</small></div><button className="btn" onClick={() => edit(null)}>取消</button></div>
            {form}
          </li>
        )}
      </ul>
      {servers.length === 0 && open === null && <p className="data-empty">还没有接入任何服务。</p>}
      {open !== servers.length && (
        <Row title="添加服务" note="填一个网址，或者一条在本机启动的命令">
          <button className="btn" disabled={connecting || !servers.length} onClick={() => refresh(true)}>{connecting ? "连接中…" : "全部重新连接"}</button>
          <button className="btn ink" onClick={() => edit(servers.length)}>添加</button>
        </Row>
      )}
    </section>
  );
}
