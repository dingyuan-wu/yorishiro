import { CSSProperties, useEffect, useState } from "react";
import { api, Config, Model } from "./api";
import { useArmed } from "./RoleEditor";
import { Switch, Row, Save } from "./SettingFields";

const BUDGET = { min: 8000, max: 64000, step: 1000, def: 24000 };

const TOOL_LABELS: Record<string, string> = { write_file: "写文件", open: "打开网址或应用" };

/** 地址是不是指向本机。空地址按本机算（沿用上面的配置） */
function isLocal(url: string) {
  if (!url.trim()) return true;
  try {
    return ["localhost", "127.0.0.1", "[::1]", "0.0.0.0"].includes(new URL(url).hostname);
  } catch {
    return true;
  }
}

export function ModelPane({ cfg, save, slug }: { cfg: Config; save: Save; slug?: string }) {
  /** 正在编辑的列表；点「保存」才写进配置 */
  const [draft, setDraft] = useState<Model[]>(cfg.models);
  /** 展开编辑的是第几个。还没填模型名的那个默认展开 */
  const [open, setOpen] = useState<number | null>(() => {
    const i = cfg.models.findIndex((m) => !m.model);
    return i < 0 ? null : i;
  });
  const [reveal, setReveal] = useState(false);
  const [test, setTest] = useState<{ state: "idle" | "busy" | "ok" | "fail"; text: string }>({ state: "idle", text: "还没测过" });
  const [budget, setBudget] = useState(cfg.history_budget);
  const [allowedDirs, setAllowedDirs] = useState(cfg.agent.allowed_dirs.join("\n"));
  const [trustedDirs, setTrustedDirs] = useState(cfg.agent.trusted_dirs.join("\n"));
  const [armed, arm] = useArmed();
  // 别处保存了设置（同一页的开关、滑块）或外部重读配置时，同步未处于编辑态的列表与输入项
  useEffect(() => {
    if (open === null) setDraft(cfg.models);
  }, [cfg, open]);
  useEffect(() => {
    setBudget(cfg.history_budget);
  }, [cfg.history_budget]);
  const allowedKey = cfg.agent.allowed_dirs.join("\n");
  const trustedKey = cfg.agent.trusted_dirs.join("\n");
  useEffect(() => setAllowedDirs(allowedKey), [allowedKey]);
  useEffect(() => setTrustedDirs(trustedKey), [trustedKey]);

  const frac = (v: number) => Math.min(1, Math.max(0, (v - BUDGET.min) / (BUDGET.max - BUDGET.min)));
  const commitBudget = (v = budget) => v !== cfg.history_budget && save({ history_budget: v });
  const edit = (i: number, patch: Partial<Model>) => setDraft(draft.map((m, k) => (k === i ? { ...m, ...patch } : m)));
  const toggle = (i: number | null) => {
    setOpen(i);
    setDraft(cfg.models); // 换一行或收起时，没保存的改动丢掉
    setTest({ state: "idle", text: "还没测过" });
    setReveal(false);
  };

  async function commit(i: number) {
    const before = cfg.models[i]?.name;
    const name = draft[i].name.trim();
    const models = draft.map((m, k) => (k === i ? { ...m, name } : m));
    // 改了名字，引用它的地方要跟着改
    const ok = await save({
      models,
      ...(before === cfg.default_model && { default_model: name }),
      ...(before && before === cfg.agent.model && { agent_model: name }),
      ...(before && before === cfg.orchestrator_model && { orchestrator_model: name }),
      ...(before && before === cfg.background_model && { background_model: name }),
    });
    // 没存成（比如重名）就留着表单，改动还在
    if (ok) setOpen(null);
  }
  async function runTest(m: Model) {
    setTest({ state: "busy", text: "连接中…" });
    try {
      // 用输入框里当前的值，不要求先保存
      await api.testConnection(m.base_url, m.model, m.api_key);
      setTest({ state: "ok", text: "已连通" });
    } catch (e) {
      setTest({ state: "fail", text: String(e) });
    }
  }
  function add() {
    setDraft([...cfg.models, { name: "", base_url: "http://localhost:11434/v1", model: "", api_key: "" }]);
    setOpen(cfg.models.length);
    setTest({ state: "idle", text: "还没测过" });
  }

  const host = (url: string) => {
    try {
      return new URL(url).host;
    } catch {
      return url || "未填地址";
    }
  };
  const remote = cfg.models.filter((m) => !isLocal(m.base_url)).map((m) => m.name);

  return (
    <section className="pane">
      <header><h2 className="h">MODELS</h2><p>可以配多个，任何 OpenAI 兼容接口都行。默认的那个是主模型，对话时可以在顶栏临时换。</p></header>
      <ul className="roles">
        {draft.map((m, i) => {
          const saved = cfg.models[i];
          const isDefault = saved?.name === cfg.default_model;
          return (
            <li key={i} className="model">
              <div className="model-row">
                <span className="av">{(m.name || "?").slice(0, 1).toUpperCase()}</span>
                <div>
                  <b>{m.name || "新模型"}</b>
                  <small>{m.model || "未填模型名"} · {host(m.base_url)}{isDefault && " · 默认"}</small>
                </div>
                {saved && !isDefault && <button className="btn" onClick={() => save({ default_model: saved.name })}>设为默认</button>}
                <button className="btn" onClick={() => toggle(open === i ? null : i)}>{open === i ? "收起" : "编辑"}</button>
                {saved && (
                  <button
                    className={armed === `m${i}` ? "btn warn" : "btn"}
                    disabled={cfg.models.length < 2}
                    onClick={() => arm(`m${i}`, () => save({ models: cfg.models.filter((_, k) => k !== i) }).then((ok) => ok && setOpen(null)))}
                  >
                    {armed === `m${i}` ? "确认删除" : "删除"}
                  </button>
                )}
              </div>
              {open === i && (
                <div className="stack model-edit">
                  <div className="two">
                    <div className="field">
                      <label htmlFor="m-name">名字</label>
                      <div className="in"><input id="m-name" value={m.name} placeholder="自己起，比如 local" onChange={(e) => edit(i, { name: e.target.value })} spellCheck={false} /></div>
                    </div>
                    <div className="field">
                      <label htmlFor="m-model">MODEL</label>
                      <div className="in"><input id="m-model" value={m.model} placeholder="服务端的模型名，必填" onChange={(e) => edit(i, { model: e.target.value })} spellCheck={false} /></div>
                    </div>
                  </div>
                  <div className="field">
                    <label htmlFor="m-url">BASE URL（更换后需重新填写密钥）</label>
                    <div className="in"><input id="m-url" value={m.base_url} onChange={(e) => edit(i, { base_url: e.target.value, api_key: "" })} spellCheck={false} /></div>
                  </div>
                  <div className="field">
                    <label htmlFor="m-key">API KEY</label>
                    <div className="in">
                      <input id="m-key" type={reveal ? "text" : "password"} value={m.api_key} placeholder="本地模型可留空" onChange={(e) => edit(i, { api_key: e.target.value })} />
                      <button type="button" onClick={() => setReveal(!reveal)}>{reveal ? "隐藏" : "显示"}</button>
                    </div>
                  </div>
                  <Row title="可以开关思考" note="本地的思考型模型打开它。对话里选中它时，模型下拉旁边会多一个「思考」开关；关着时直接回复，快很多">
                    <Switch on={!!m.thinking} label="可以开关思考" onChange={(on) => edit(i, { thinking: on })} />
                  </Row>
                  <div className="model-acts">
                    <span className="test-out">
                      {test.state !== "idle" && (
                        <i className={test.state === "busy" ? "led on" : "led"} style={test.state === "ok" ? { background: "var(--ink)" } : undefined} />
                      )}{" "}
                      {test.text}
                    </span>
                    <button className="btn" disabled={test.state === "busy"} onClick={() => runTest(m)}>测试连接</button>
                    <button className="btn pri" disabled={!m.name.trim()} onClick={() => commit(i)}>保存</button>
                  </div>
                </div>
              )}
            </li>
          );
        })}
      </ul>
      {draft.length === cfg.models.length && (
        <Row title="添加模型" note="比如再加一个云端的，用来办事或对比效果">
          <button className="btn ink" onClick={add}>添加</button>
        </Row>
      )}

      <Row title="上下文上限" note="一次发给模型的全部内容的上限，包括人设、记忆、工具说明和对话原文，按模型能装下多少来选。快到上限时自动少带对话原文">
        <div className="seg">
          {[16000, 32000, 64000, 128000].map((n) => (
            <button key={n} type="button" aria-pressed={cfg.context_limit === n} onClick={() => save({ context_limit: n })}>{n / 1000}K</button>
          ))}
        </div>
      </Row>
      <div className="row" style={{ display: "block" }}>
        <div className="budget-head">
          <div><b>对话原文上限</b><small>每轮带给模型的最近对话，只算你和她说的话。更早的会概括进摘要。调大她记得的原话更多，但本机模型更慢、人设更容易漂</small></div>
          <div className="budget-num"><b>{budget}</b><span className="mono">TOKENS · 约 {budget >= 10000 ? `${+(budget / 10000).toFixed(1)} 万` : budget} 字</span></div>
        </div>
        <div className="meter" style={{ "--f": frac(budget), "--d": frac(BUDGET.def) } as CSSProperties}>
          <div className="meter-dots" /><div className="meter-fill" /><i className="meter-def" />
          <input
            type="range"
            min={BUDGET.min}
            max={BUDGET.max}
            step={BUDGET.step}
            value={budget}
            aria-label="对话原文上限"
            onChange={(e) => setBudget(+e.target.value)}
            // 松手或按完键才保存，拖动过程中不写盘
            onPointerUp={() => commitBudget()}
            onKeyUp={() => commitBudget()}
          />
        </div>
        <div className="meter-scale mono">
          <span>8K · 人设更稳</span>
          {budget !== BUDGET.def && (
            <button type="button" onClick={() => { setBudget(BUDGET.def); commitBudget(BUDGET.def); }}>恢复默认 24K</button>
          )}
          <span>记得更久 · 64K</span>
        </div>
      </div>

      <Row title="情绪与角色底线" note="情绪反映到立绘。本机模型还会检查角色底线，明显越界的普通回复保留在历史中，可手动恢复到上下文。与输入建议共用请求">
        <Switch on={cfg.judge} label="情绪与角色底线" onChange={(on) => save({ judge: on })} />
      </Row>
      <Row title="猜你下一句" note="每句回复之后猜你接下来想说什么，显示在输入框里，按 Tab 填进去。两项同时开启时共用一次请求">
        <Switch on={cfg.suggest} label="猜你下一句" onChange={(on) => save({ suggest: on })} />
      </Row>
      <Row title="主动开口" note="最近在聊的角色会主动找你：早上打招呼、日程开始前提醒、你停下一阵后说一句。夜里不打扰，每个角色一天最多十次。应用开着才有">
        <Switch on={cfg.greet} label="主动开口" onChange={(on) => save({ greet: on })} />
      </Row>
      {slug && <Row title="允许当前角色主动开口" note={slug}>
        <Switch on={!cfg.greet_muted.includes(slug)} label="允许当前角色主动开口" onChange={(on) => save({ greet_muted: on ? cfg.greet_muted.filter((v) => v !== slug) : [...cfg.greet_muted, slug] })} />
      </Row>}
      <Row title="主动开口时段" note="本地时间，结束点起静音">
        {[0, 1].map((i) => <select key={i} aria-label={i ? "结束时间" : "开始时间"} value={cfg.greet_hours[i]}
          onChange={(e) => save({ greet_hours: i ? [cfg.greet_hours[0], Number(e.target.value)] : [Number(e.target.value), cfg.greet_hours[1]] })}>
          {Array.from({ length: 25 }, (_, h) => <option key={h} value={h} disabled={i ? h <= cfg.greet_hours[0] : h >= cfg.greet_hours[1]}>{h} 点</option>)}
        </select>)}
      </Row>
      <Row title="主动发图" note="每天首次闲聊问候时允许免确认画图，仅限本机生图服务">
        <Switch on={cfg.greet_image} label="主动发图" onChange={(on) => save({ greet_image: on })} />
      </Row>
      <Row title="编排模型" note="判断是否调用工具。可选择轻量本机模型，会读取最近对话及相关上下文。">
        <select className="model-pick" value={cfg.orchestrator_model} aria-label="编排模型" onChange={(e) => save({ orchestrator_model: e.target.value })}>
          <option value="">跟随主模型</option>
          {cfg.models.filter((m) => {
            try { return ["localhost", "127.0.0.1", "[::1]"].includes(new URL(m.base_url).hostname); }
            catch { return false; }
          }).map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
        </select>
      </Row>
      <Row title="后台模型" note="摘要、整理记忆、写她的日子这些对话之外的事交给它，会读对话原文。出错时退回主模型">
        <select className="model-pick" value={cfg.background_model} aria-label="后台模型" onChange={(e) => save({ background_model: e.target.value })}>
          <option value="">跟随主模型</option>
          {cfg.models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
        </select>
      </Row>

      <header style={{ marginTop: 26 }}>
        <h2 className="h">TOOLS</h2>
        <p>角色办事时用哪个模型、能碰哪些地方。</p>
      </header>
      <Row title="办事模型" note="主模型会读取对话并编排任务。私密或引用原文的任务要求本机主模型。其他任务可交给此模型，它会收到任务说明和工具结果">
        <select className="model-pick" value={cfg.agent.model} aria-label="办事模型" onChange={(e) => save({ agent_model: e.target.value })}>
          <option value="">跟随主模型</option>
          {cfg.models.map((m) => <option key={m.name} value={m.name}>{m.name}</option>)}
        </select>
      </Row>
      <Row title="日历和提醒事项">
        <Switch on={cfg.agent.calendar} label="日历和提醒事项" onChange={(on) => save({ agent_calendar: on })} />
      </Row>
      {(["search_url", "search_key", "feishu_cli"] as const).map((key) => {
        const label = { search_url: "搜索服务地址", search_key: "搜索密钥", feishu_cli: "飞书 CLI 绝对路径" }[key];
        return <Row key={key} title={label} note={key === "search_url" ? "留空关闭搜索。更换地址会清空原密钥，请核对服务后重新填写" : undefined}>
          <div className="in"><input key={cfg.agent[key]} aria-label={label} type={key === "search_key" ? "password" : "text"}
            defaultValue={cfg.agent[key]} spellCheck={false} onBlur={(e) => {
              const value = e.target.value.trim();
              if (value !== cfg.agent[key]) void save({ ["agent_" + key]: value });
            }} /></div>
        </Row>;
      })}
      <Row title="执行命令" note="默认关闭。打开后角色可以提出要执行的命令，只读的命令（ls、cat、grep 这类）直接执行，但碰到家目录之外、点开头的文件或 Library 时照样问；其他的每一条都会先给你看原文，由你确认">
        <Switch on={cfg.agent.shell} label="允许角色提出要执行的命令" onChange={(on) => save({ agent_shell: on })} />
      </Row>
      <Row
        title="不再询问的操作"
        note={cfg.agent.auto_approve.length ? "点一下撤销，下次又会先问你" : "还没有。在确认卡片上选「以后不再问」后会出现在这里"}
      >
        <div style={{ display: "flex", gap: 6, flexWrap: "wrap", justifyContent: "flex-end" }}>
          {cfg.agent.auto_approve.map((name) => (
            <button key={name} className="btn chip" onClick={() => save({ revoke_approval: name })}>
              {TOOL_LABELS[name] ?? name}　×
            </button>
          ))}
        </div>
      </Row>
      <div className="stack">
        <div className="field">
          <label htmlFor="g-dirs">允许读写的目录（一行一个）</label>
          <textarea
            id="g-dirs"
            rows={3}
            spellCheck={false}
            value={allowedDirs}
            placeholder={"留空则角色不能读写任何文件\n~/Documents/notes"}
            onChange={(e) => setAllowedDirs(e.target.value)}
            onBlur={(e) => {
              const dirs = e.target.value.split("\n").map((l) => l.trim()).filter(Boolean);
              if (dirs.join("\n") !== allowedKey) save({ agent_allowed_dirs: dirs });
            }}
          />
        </div>
        <div className="field">
          <label htmlFor="g-trust">完全放手的目录（一行一个）</label>
          <textarea
            id="g-trust"
            rows={3}
            spellCheck={false}
            value={trustedDirs}
            placeholder={"在这些目录里写文件不再问；cd 进去跑的命令也不问，但放在沙箱里跑：不能联网，只能写这些目录\n~/code/some-project"}
            onChange={(e) => setTrustedDirs(e.target.value)}
            onBlur={(e) => {
              const dirs = e.target.value.split("\n").map((l) => l.trim()).filter(Boolean);
              if (dirs.join("\n") !== trustedKey) save({ agent_trusted_dirs: dirs });
            }}
          />
        </div>
      </div>
      {remote.length > 0 && (
        <p className="notice">
          <b>不在本机：</b>{remote.join("、")}。用到它们时，对话内容和工具读到的东西（文件、网页）会发到对应的地址。
        </p>
      )}
    </section>
  );
}
