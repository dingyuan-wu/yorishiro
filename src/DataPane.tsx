import { CSSProperties, ReactNode, useCallback, useEffect, useRef, useState } from "react";
import { api, ChronicleEntry, DataOverview, RoleData } from "./api";
import { useAvatars } from "./avatars";
import { useArmed } from "./RoleEditor";
import { Row } from "./SettingFields";

const size = (bytes: number) =>
  bytes >= 1 << 30 ? `${(bytes / (1 << 30)).toFixed(1)} GB` : bytes >= 1 << 20 ? `${(bytes / (1 << 20)).toFixed(1)} MB` : `${Math.max(bytes ? 1 : 0, Math.round(bytes / 1024))} KB`;
/** 占用条里各段的颜色，和 parts 的顺序对应。图例里同时写了名字和大小，不只靠颜色区分 */
const REPEATS: Record<string, string> = { hourly: "每小时", daily: "每天", weekly: "每周" };
const PART_COLORS = ["var(--ink)", "var(--red)", "#1F3FE0", "#0A7D4B", "#B5179E", "#9A9A94"];

/** 数据页：数据目录里有什么、各占多少，记忆和技能的内容。每次打开重新读。 */
/** 用户档案：一段自己写的话，所有角色每轮都能看到 */
export function MePane({ fail, toast, active }: { fail: (e: unknown) => void; toast: (text: string) => void; active: boolean }) {
  const [text, setText] = useState("");
  const [saved, setSaved] = useState("");
  const dirtyRef = useRef(false);
  const [rules, setRules] = useState("");
  const [original, setOriginal] = useState<string>();
  dirtyRef.current = text !== saved;
  useEffect(() => {
    if (!active) return;
    let live = true;
    api.localRules().then((value) => {
      if (live && (original === undefined || rules === original)) {
        setRules(value);
        setOriginal(value);
      }
    }).catch((e) => live && fail(e));
    api.userProfile().then((t) => {
      if (!live) return;
      setSaved(t);
      if (!dirtyRef.current) setText(t);
    }).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [active, fail]);
  return (
    <section className="pane">
      <header><h2 className="h">YOU</h2><p>写下你是谁：怎么称呼你、长什么样、做什么、喜欢什么。所有角色共用，每一轮都会整份发给模型，所以别太长，也别写不想发出去的东西。</p></header>
      <div className="field">
        <textarea className="me-text" rows={16} maxLength={4000} value={text} aria-label="关于你" placeholder={"比如：\n名字，希望被怎么叫\n年龄、身高、发型、平时穿什么\n做什么工作，几点上下班\n喜欢什么，不喜欢什么"} onChange={(e) => setText(e.target.value)} />
      </div>
      <div className="me-foot">
        <small>{text.length} / 4000</small>
        <button className="btn ink" disabled={text === saved} onClick={() => api.saveUserProfile(text).then(() => (setSaved(text), toast("已保存，下一句话起生效"))).catch(fail)}>保存</button>
      </div>
      <div className="field">
        <label htmlFor="local-rules">补充规则 · rules.md</label>
        <small>所有角色共用，随对话发送给主模型。平台规则优先。</small>
        <textarea id="local-rules" className="me-text" rows={6} value={rules} disabled={original === undefined} onChange={(e) => setRules(e.target.value)} />
      </div>
      <div className="me-foot">
        <small>{Array.from(rules).length} / 4000</small>
        <button className="btn ink" disabled={original === undefined || original === rules || Array.from(rules).length > 4000}
          onClick={() => api.saveLocalRules(original!, rules).then(() => { setOriginal(rules); toast("规则已保存"); }).catch(fail)}>保存规则</button>
      </div>
    </section>
  );
}

type Schedules = Awaited<ReturnType<typeof api.schedules>>;
const NO_ROLES: DataOverview["roles"] = [];

/** 角色头像：有 avatar.png 用图，没有用名字的第一个字 */
const Avatar = ({ name, url, size = "" }: { name: string; url?: string; size?: "" | "xl" }) =>
  url ? <img className={`dp-av ${size}`} src={url} alt="" /> : <span className={`dp-av ${size}`}>{name.slice(0, 1)}</span>;

/** 折叠条和列表里统一用的箭头：收起 ›，展开 ⌄ */
const Chev = () => <i className="dp-chev" aria-hidden="true" />;

/** 已整理的比例：一条细条加百分比 */
const Pct = ({ done, total }: { done: number; total: number }) => {
  const p = total ? Math.round((done / total) * 100) : 0;
  return <span className="dp-pct"><i style={{ "--p": `${p}%` } as CSSProperties} />{done ? `${p}%` : "—"}</span>;
};

/** 数据页。第一层是全局的汇总和每个角色一行；点一行进到这个角色的摘要、完整记录、日子、记忆和定时任务 */
export function DataPane({ fail, current, replying, onReset, toast, active }: { fail: (e: unknown) => void; current?: string; replying?: string; onReset: () => void; toast: (text: string) => void; active: boolean }) {
  const [data, setData] = useState<DataOverview>();
  const [jobs, setJobs] = useState<Schedules>([]);
  const [drill, setDrill] = useState<string>();
  // 还没读到时给同一个空数组：每次给新的，头像就会一直重读
  const avatars = useAvatars(data?.roles ?? NO_ROLES, data);
  const load = useCallback(() => {
    api.dataOverview().then(setData).catch(fail);
    api.schedules().then(setJobs).catch(fail);
  }, [fail]);
  useEffect(() => {
    if (!active) return;
    let live = true;
    api.dataOverview().then((d) => live && setData(d)).catch((e) => live && fail(e));
    api.schedules().then((j) => live && setJobs(j)).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [active, fail]);
  const role = data?.roles.find((r) => r.slug === drill);
  if (role) {
    return <RoleDetail role={role} avatar={avatars[role.slug]} current={current} replying={replying} jobs={jobs} setJobs={setJobs} back={() => (setDrill(undefined), load())} onChanged={load} onReset={onReset} fail={fail} toast={toast} />;
  }
  const total = data?.parts.reduce((n, p) => n + p[1], 0) ?? 0;
  const images = data?.parts.find((p) => p[0] === "图片")?.[2] ?? 0;
  const num = (n: number) => <span className={n ? "dp-num" : "dp-num zero"}>{n}</span>;
  return (
    <section className="pane">
      <header><h2 className="h">DATA</h2><p>对话、角色和配置都在本机。模型配在别处时，发给它的内容除外。</p></header>
      {data && (
        <>
          <ul className="stats">
            {([["消息", data.messages], ["角色", data.roles.length], ["技能", data.skills.length], ["图片", images], ["记忆", data.roles.reduce((n, r) => n + r.memories, 0)]] as const).map(([label, n]) => (
              <li key={label}><b>{n}</b><span>{label}</span></li>
            ))}
          </ul>

          <Row title="占用空间" note={<span style={{ fontFamily: "var(--mono)" }}>{data.dir} · 共 {size(total)}</span>}>
            <button className="btn" onClick={() => api.openDataDir().catch(fail)}>在访达中显示</button>
          </Row>
          <div className="usage" role="img" aria-label={data.parts.map(([name, bytes]) => `${name} ${size(bytes)}`).join("，")}>
            {data.parts.map(([name, bytes], i) => bytes > 0 && <i key={name} style={{ flexGrow: bytes, background: PART_COLORS[i % PART_COLORS.length] }} />)}
          </div>
          <ul className="usage-key">
            {data.parts.map(([name, bytes], i) => (
              <li key={name}><i style={{ background: PART_COLORS[i % PART_COLORS.length] }} />{name}<span>{size(bytes)}</span></li>
            ))}
          </ul>

          <Row title="技能" note={<>写给她的做事说明，格式和 Claude 的 skill 一样，所有角色共用。她觉得用得上时会自己打开；对话里以 <span style={{ fontFamily: "var(--mono)" }}>/名字</span> 开头是指定用它</>}>
            <button className="btn" onClick={() => api.openDataDir("skills").catch(fail)}>打开文件夹</button>
          </Row>
          {data.skills.length === 0 ? <p className="data-empty">还没有技能</p> : (
            <ul className="data-list">
              {data.skills.map((k) => <li key={k.name}><div><b>/{k.name}</b><span>{k.description}</span></div></li>)}
            </ul>
          )}

          <div className="dp-sec"><h3>角色</h3><small>点进去看她的对话摘要、完整记录、日子、记忆和定时任务</small></div>
          <div className="dp-card dp-rows">
            <div className="dp-th"><span>角色</span><span>消息</span><span>记忆</span><span>定时</span><span>已整理</span><span /></div>
            <ul>
              {data.roles.map((r) => (
                <li key={r.slug}>
                  <button onClick={() => setDrill(r.slug)}>
                    <span className="dp-nm"><Avatar name={r.name} url={avatars[r.slug]} /><div><b>{r.name}</b><small>{r.mood || "还没有心情记录"}</small></div></span>
                    {num(r.messages)}{num(r.memories)}{num(jobs.filter((j) => j.role === r.slug).length)}
                    <Pct done={r.summarized} total={r.messages} />
                    <Chev />
                  </button>
                </li>
              ))}
            </ul>
          </div>
        </>
      )}
    </section>
  );
}

/** 数据页里一个角色的详情：每类数据一个折叠条，收起时一行写着概况 */
function RoleDetail({ role, avatar, current, replying, jobs, setJobs, back, onChanged, onReset, fail, toast }: {
  role: DataOverview["roles"][number]; avatar?: string; current?: string; replying?: string; jobs: Schedules; setJobs: (f: (l: Schedules) => Schedules) => void;
  back: () => void; onChanged: () => void; onReset: () => void; fail: (e: unknown) => void; toast: (text: string) => void;
}) {
  const [rd, setRd] = useState<RoleData>();
  const [open, setOpen] = useState<Record<string, boolean>>({ summary: true });
  const reload = useCallback(() => api.roleData(role.slug).then(setRd).catch(fail), [role.slug, fail]);
  useEffect(() => {
    let live = true;
    api.roleData(role.slug).then((d) => live && setRd(d)).catch((e) => live && fail(e));
    return () => {
      live = false;
    };
  }, [role.slug, fail]);
  const [armed, arm] = useArmed();
  const who = role.name;
  const isCurrent = role.slug === current;
  const isReplying = role.slug === replying;
  const mine = jobs.filter((j) => j.role === role.slug);
  async function editMemory(entry: RoleData["memories"][number], content: string | null, expires = entry.expires) {
    try {
      await api.editMemory(role.slug, entry, content, expires);
      await reload();
      onChanged();
      toast(content === null ? "已删除记忆" : "已保存记忆");
    } catch (e) {
      fail(e);
    }
  }

  async function reset(memory: boolean) {
    try {
      const n = await api.resetRole(role.slug, memory);
      if (isCurrent) onReset();
      await reload();
      onChanged();
      toast(memory ? `和${who}的对话和记忆都清空了` : `清空了 ${n} 条消息`);
    } catch (e) {
      fail(e);
    }
  }
  const fold = (key: string, title: string, hint: string, body: ReactNode) => (
    <div className="dp-card dp-fold" key={key}>
      <button aria-expanded={!!open[key]} onClick={() => setOpen((o) => ({ ...o, [key]: !o[key] }))}><Chev /><h4>{title}</h4><small>{hint}</small></button>
      {open[key] && <div>{body}</div>}
    </div>
  );
  const s = rd?.state;
  // 完整记录按天分组，新的在前（后端给的已经是新的在前）
  const days = (rd?.chronicle ?? []).reduce<[string, ChronicleEntry[]][]>((out, e) => {
    const day = e.from.slice(0, 10) || e.id.slice(0, 10);
    const last = out[out.length - 1];
    if (last && last[0] === day) last[1].push(e);
    else out.push([day, [e]]);
    return out;
  }, []);
  return (
    <section className="pane">
      <div className="dp-crumb"><button className="btn" onClick={back}>← 数据</button><span className="mono">DATA / <b>{who}</b></span></div>
      <div className="dp-head"><Avatar name={who} url={avatar} size="xl" /><div><h3>{who}</h3><span className="mono">{role.messages} 条消息</span></div></div>
      {rd && s && (
        <>
          {fold("summary", "对话摘要", rd.summary ? `已整理 ${rd.summarized} 条 · ${rd.summary}` : "还没有", rd.summary ? (
            <>
              <blockquote className="dp-quote">{rd.summary}</blockquote>
              <div className="dp-cover"><span>已整理 {rd.summarized} / {role.messages} 条</span><Pct done={rd.summarized} total={role.messages} /></div>
              <p className="data-empty">每轮带给她的「现在进行到哪了」：后台每整理一段，就按最近的对话重新梳理一遍。更早的细节在完整记录里</p>
            </>
          ) : <p className="data-empty">还没有。聊过一段、你停下来之后，后台会整理</p>)}

          {fold("chronicle", "完整记录", rd.chronicle.length ? `${rd.chronicle.length} 段 · 最近：${rd.chronicle[0].title}` : "还没有", (
            <>
              {days.length === 0 ? <p className="data-empty">还没有。聊过一段、你停下来之后，后台会把这一段记下来</p> : days.map(([day, entries]) => (
                <div className="dp-day" key={day}>
                  <span className="mono">{day}</span>
                  <ul className="data-list">
                    {entries.map((e) => <ChronicleItem key={e.id} role={role.slug} e={e} onChanged={reload} fail={fail} toast={toast} />)}
                  </ul>
                </div>
              ))}
              <p className="data-empty">一段只写一次，之后的整理不会改写它。清空对话时留着，全部重置才删。{who}自己也能查、改、删</p>
            </>
          ))}

          {fold("day", "她的日子", [rd.day?.[0], s.mood].filter(Boolean).join(" · ") || "还没写过", (
            <>
              {rd.day && (
                <ul className="dp-tl">
                  {rd.day[1].split("\n").filter((l) => l.trim()).map((line, i) => {
                    const k = line.indexOf("：");
                    const [t, x] = k > 0 && k < 6 ? [line.slice(0, k), line.slice(k + 1)] : ["", line];
                    return <li key={i} className={t === "惦记着" ? "mind" : ""}><span>{t}</span><i /><p>{x}</p></li>;
                  })}
                </ul>
              )}
              {s.mood && <div className="dp-mood">{s.mood}</div>}
              {s.on_mind.length > 0 && <ul className="dp-minds">{s.on_mind.map((x) => <li key={x}>{x}</li>)}</ul>}
              {s.dates.length > 0 && <div className="dp-chips">{s.dates.map((d) => <span key={d.date + d.what}>{d.date} · {d.what}</span>)}</div>}
              {!rd.day && !s.mood && !s.on_mind.length && <p className="data-empty">还没有，聊过之后后台会写</p>}
            </>
          ))}

          {fold("memory", "长期记忆", rd.memories.length ? `${rd.memories.length} 个文件 · ${rd.memories.map((m) => m.name).join("、")}` : "还没有", (
            <>
              {rd.memories.length === 0 ? <p className="data-empty">{who}还没有记忆。聊到关于你的事时她会自己记下来</p> : (
                <ul className="data-list">
                  {rd.memories.map((m) => (
                    <li key={m.name}>
                      <details>
                        <summary><b>{m.name}</b><span>{m.expired && "已过期 · "}{m.proposal && "待确认 · "}{m.description}</span></summary>
                        <form key={JSON.stringify(m)} onSubmit={(e) => {
                          e.preventDefault();
                          const data = new FormData(e.currentTarget);
                          void editMemory(m, String(data.get("content") ?? ""), String(data.get("expires") ?? ""));
                        }}>
                          {m.proposal && <div>
                            <b>建议更新，尚未生效（另有 {m.queued.length} 条待审核）</b>
                            <pre>{m.proposal}</pre>
                            <button type="button" className="btn chip" disabled={isReplying} onClick={() => editMemory(m, m.proposal!)}>采用建议</button>
                          </div>}
                          <label>到期日（当天起停用，留空长期有效）<input type="date" name="expires" defaultValue={m.expires} /></label>
                          <textarea name="content" aria-label={m.name + " 记忆正文"} rows={5} defaultValue={m.content} required />
                          <div className="dp-foot">
                            <button type="submit" className="btn chip" disabled={isReplying}>{m.proposal ? "保存正文并忽略建议" : "保存记忆"}</button>
                            <button type="button" className="btn chip warn" disabled={isReplying}
                              onClick={() => arm("memory-" + m.name, () => editMemory(m, null))}>
                              {armed === "memory-" + m.name ? "再点一次确认删除" : "删除记忆"}
                            </button>
                          </div>
                        </form>
                      </details>
                    </li>
                  ))}
                </ul>
              )}
              <div className="dp-foot"><small>普通的 md 文件，可以直接改或者删</small><button className="btn chip" onClick={() => api.openDataDir("memory", role.slug).catch(fail)}>打开文件夹</button></div>
            </>
          ))}

          {fold("jobs", "定时任务", mine.length ? mine.map((j) => `${fmtAt(j.at)} ${j.text}`).join("；") : "没有", mine.length === 0 ? <p className="data-empty">现在没有排着的。可以跟{who}说“明早九点提醒我……”</p> : (
            <ul className="dp-jobs">
              {mine.map((j) => (
                <li key={j.id}>
                  <time>{fmtAt(j.at)}</time><span>{j.claim && "执行中或结果待核对 · "}{j.text}</span>{j.repeat && <em>{REPEATS[j.repeat] ?? j.repeat}</em>}
                  <button className="btn chip" onClick={() => api.cancelSchedule(j.id).then(() => setJobs((l) => l.filter((x) => x.id !== j.id))).catch(fail)}>取消</button>
                </li>
              ))}
            </ul>
          ))}
        </>
      )}
      <div className="dp-danger">
        <div><b>清空和{who}的对话</b><small>清空对话只删消息、摘要和任务清单，她还记得长期记忆和完整记录里的事；全部重置连记忆、完整记录、她的日子和心情一起删，像刚认识一样。删了找不回来</small></div>
        <button className={armed === "clear" ? "btn warn" : "btn"} disabled={isReplying} onClick={() => arm("clear", () => reset(false))}>{armed === "clear" ? "再点一次确认" : "清空对话"}</button>
        <button className={armed === "reset" ? "btn warn" : "btn"} disabled={isReplying} onClick={() => arm("reset", () => reset(true))}>{armed === "reset" ? "再点一次确认" : "全部重置"}</button>
      </div>
    </section>
  );
}

/** 完整记录里的一段：点开看全文，可以就地改、删 */
function ChronicleItem({ role, e, onChanged, fail, toast }: { role: string; e: ChronicleEntry; onChanged: () => void; fail: (e: unknown) => void; toast: (text: string) => void }) {
  const [edit, setEdit] = useState<{ title: string; content: string }>();
  const [armed, arm] = useArmed();
  // 同一天只写时刻
  const time = e.to.slice(0, 10) === e.from.slice(0, 10) ? `${e.from.slice(11)}–${e.to.slice(11)}` : `${e.from} – ${e.to}`;
  const save = () => edit && api.chronicleSave(role, e.id, edit.title, edit.content).then(() => (setEdit(undefined), onChanged(), toast("这一段改好了"))).catch(fail);
  const remove = () => api.chronicleDelete(role, e.id).then(() => (onChanged(), toast("这一段删掉了"))).catch(fail);
  return (
    <li>
      <details>
        <summary><b className="dp-ctitle">{e.title}</b><span>{time}</span></summary>
        {edit ? (
          <div className="dp-edit">
            <input className="me-text" value={edit.title} aria-label="标题" onChange={(ev) => setEdit({ ...edit, title: ev.target.value })} />
            <textarea className="me-text" rows={6} value={edit.content} aria-label="内容" onChange={(ev) => setEdit({ ...edit, content: ev.target.value })} />
            <div><button className="btn chip" onClick={() => setEdit(undefined)}>取消</button><button className="btn chip ink" disabled={!edit.content.trim()} onClick={save}>保存</button></div>
          </div>
        ) : (
          <>
            <pre>{e.content}</pre>
            <div className="dp-acts">
              <button className="btn chip" onClick={() => setEdit({ title: e.title, content: e.content })}>编辑</button>
              <button className={armed === "del" ? "btn chip warn" : "btn chip"} onClick={() => arm("del", remove)}>{armed === "del" ? "再点一次确认" : "删除"}</button>
            </div>
          </>
        )}
      </details>
    </li>
  );
}

const fmtAt = (at: number) => new Date(at * 1000).toLocaleString("zh-CN", { month: "numeric", day: "numeric", hour: "2-digit", minute: "2-digit" });
