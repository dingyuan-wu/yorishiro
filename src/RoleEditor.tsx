import { useEffect, useMemo, useRef, useState } from "react";
import { api, Role } from "./api";
import { check, Files, isBinary, nameOf, newRoleFiles } from "./roleFiles";

interface Props {
  roles: Role[];
  /** 正在对话的角色 */
  slug?: string;
  /** 对话正在生成：这时不让切换或删除角色 */
  busy: boolean;
  onSwitch: (slug: string) => void;
  reloadRoles: () => Promise<void>;
  toast: (text: string) => void;
}

type Editing = { mode: "new" } | { mode: "edit"; slug: string };

const MAX_IMAGE_BYTES = 10 * 1024 * 1024;

/** 危险操作要点两次：第一次变成确认字样，3 秒不点就恢复 */
export function useArmed() {
  const [armed, setArmed] = useState<string | null>(null);
  const timer = useRef<number>();
  useEffect(() => () => clearTimeout(timer.current), []);
  const arm = (key: string, fn: () => void) => {
    clearTimeout(timer.current);
    if (armed === key) {
      setArmed(null);
      fn();
    } else {
      setArmed(key);
      timer.current = window.setTimeout(() => setArmed(null), 3000);
    }
  };
  return [armed, arm] as const;
}

type Row =
  | { kind: "dir"; dir: string; depth: number; label: string; note: string; shut: boolean }
  | { kind: "file"; path: string; depth: number; label: string; note: string; empty: boolean };

/** 立绘能存成的文件，和后端的 AVATAR_FILES 一致 */
const ART_FILES = [
  ["avatar.png", "缩略图"],
  ["sprites/idle.png", "对话 · 平静"],
  ["sprites/blink.png", "对话 · 闭眼"],
  ["sprites/think.png", "对话 · 在想"],
  ["sprites/poke.png", "对话 · 不耐烦"],
  ["sprites/pleased.png", "对话 · 还行"],
  ["sprites/listen.png", "对话 · 在听"],
  ["sprites/talk.png", "对话 · 说话中"],
  ["refs/1.png", "画她时的参考图 1"],
  ["refs/2.png", "画她时的参考图 2"],
  ["refs/3.png", "画她时的参考图 3"],
  ["refs/4.png", "画她时的参考图 4"],
  ...Object.entries({ identity: "肖像", daily: "日常", classic: "经典", illustration: "插画", private: "私密（手选）" })
    .flatMap(([group, title]) => (group === "private" ? [1, 2, 3, 4, 5, 6, 7, 8] : [1, 2, 3, 4]).map((n) => [`refs/${group}/${n}.png`, `${title} · 参考图 ${n}`] as const)),
] as const;

export default function RoleEditor({ roles, slug, busy, onSwitch, reloadRoles, toast }: Props) {
  const [editing, setEditing] = useState<Editing | null>(null);
  /** 文本文件的当前内容 */
  const [files, setFiles] = useState<Files>({});
  /** 盘上的内容，用来算哪些文件改过 */
  const [saved, setSaved] = useState<Files>({});
  /** 图片等不在文本框里编辑的文件 */
  const [binaries, setBinaries] = useState<string[]>([]);
  const [current, setCurrent] = useState("prompt.md");
  const [avatar, setAvatar] = useState<string>();
  const [newName, setNewName] = useState("");
  const [restore, setRestore] = useState(false);
  const [newSlug, setNewSlug] = useState("");
  const [armed, arm] = useArmed();
  const fail = (e: unknown) => toast(String(e));
  /** 生成立绘：null 表示没在填提示词 */
  const [useIdle, setUseIdle] = useState(false);
  const canUseIdle = binaries.includes("sprites/idle.png");
  const [artPrompt, setArtPrompt] = useState<string | null>(null);
  const [drawing, setDrawing] = useState(false);
  const upload = useRef<HTMLInputElement>(null);
  /** 上传或生成的图存成哪一张 */
  const [skinName, setSkinName] = useState("");
  const [artFile, setArtFile] = useState<string>(ART_FILES[0][0]);
  const artTarget = skinName && artFile.startsWith("sprites/") ? artFile.replace("sprites/", "skins/" + skinName + "/") : artFile;
  const [saving, setSaving] = useState(false);
  const openSeq = useRef(0);
  const editingRef = useRef<Editing | null>(null);
  editingRef.current = editing;

  async function saveAvatar(roleSlug: string, targetFile: string, png: Uint8Array) {
    if (png.byteLength > MAX_IMAGE_BYTES) throw new Error("图片超过 10 MB");
    await api.setAvatar(roleSlug, targetFile, png);
    if (editingRef.current?.mode === "edit" && editingRef.current.slug === roleSlug) {
      if (targetFile === "avatar.png") setAvatar(URL.createObjectURL(new Blob([png.slice()], { type: "image/png" })));
      setBinaries((b) => (b.includes(targetFile) ? b : [...b, targetFile]));
    }
    toast(`已保存为 ${targetFile}`);
  }
  async function draw(roleSlug: string) {
    if (!artPrompt?.trim() || drawing) return;
    const targetFile = artTarget;
    setDrawing(true);
    try {
      const [image] = await api.generateImage(artPrompt, "1024x1024", undefined, canUseIdle && useIdle ? roleSlug : undefined);
      if (!image?.b64) throw new Error("没有生成出图片");
      await saveAvatar(roleSlug, targetFile, Uint8Array.from(atob(image.b64), (c) => c.charCodeAt(0)));
      if (editingRef.current?.mode === "edit" && editingRef.current.slug === roleSlug) setArtPrompt(null);
    } catch (e) {
      fail(e);
    } finally {
      setDrawing(false);
    }
  }

  // 文件下拉
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const [shut, setShut] = useState<Set<string>>(new Set());
  const [active, setActive] = useState(0);
  const [adding, setAdding] = useState<string | null>(null);
  const picker = useRef<HTMLDivElement>(null);
  const pickerButton = useRef<HTMLButtonElement>(null);

  const dirty = Object.keys(files).filter((p) => files[p] !== saved[p]);
  const isNew = editing?.mode === "new";
  const slugBad = newSlug !== "" && !/^[a-z0-9][a-z0-9-]*$/.test(newSlug);

  useEffect(() => () => void (avatar && URL.revokeObjectURL(avatar)), [avatar]);

  async function openRole(roleSlug: string) {
    const seq = ++openSeq.current;
    try {
      const paths = await api.roleFiles(roleSlug);
      const decoder = new TextDecoder();
      const texts = await Promise.all(
        paths
          .filter((p) => !isBinary(p))
          .map(async (p) => [p, decoder.decode(await api.readRoleFile(roleSlug, p))] as const),
      );
      const avatarBytes = paths.includes("avatar.png") ? await api.readRoleFile(roleSlug, "avatar.png") : undefined;
      if (openSeq.current !== seq) return;
      const loaded = Object.fromEntries(texts);
      setFiles(loaded);
      setSaved(loaded);
      setBinaries(paths.filter(isBinary));
      setCurrent("prompt.md" in loaded ? "prompt.md" : (paths[0] ?? "prompt.md"));
      setAvatar(avatarBytes ? URL.createObjectURL(new Blob([avatarBytes], { type: "image/png" })) : undefined);
      setSkinName("");
      setUseIdle(false);
      setArtPrompt(null);
      setEditing({ mode: "edit", slug: roleSlug });
    } catch (e) {
      if (openSeq.current === seq) fail(e);
    }
  }

  function openNew() {
    ++openSeq.current;
    setFiles(newRoleFiles());
    setSaved({});
    setBinaries([]);
    setCurrent("prompt.md");
    setAvatar(undefined);
    setNewName("");
    setNewSlug("");
    setRestore(false);
    setEditing({ mode: "new" });
  }

  async function save() {
    if (!editing || saving) return;
    setSaving(true);
    try {
      if (editing.mode === "new") {
        if (!newName.trim() || !newSlug || slugBad) return toast("先填名字和目录名");
        await api.createRole(newSlug, Object.entries(files), restore);
        await reloadRoles();
        setSaved(files);
        setEditing({ mode: "edit", slug: newSlug });
        toast("已创建");
      } else {
        if (!dirty.length) return toast("没有改动");
        await api.saveRoleFiles(editing.slug, dirty.map((p) => [p, files[p]]));
        setSaved(files);
        await reloadRoles();
        toast("已保存");
      }
    } catch (e) {
      fail(e);
    } finally {
      setSaving(false);
    }
  }

  async function remove(slug: string) {
    try {
      await api.deleteRole(slug);
      await reloadRoles();
      toast("已移到废纸篓");
    } catch (e) {
      fail(e);
    }
  }

  // ---- 文件下拉：从路径生成树，任意层子目录都行
  const checks = useMemo(() => check(files, binaries), [files, binaries]);
  const paths = useMemo(() => [...Object.keys(files), ...binaries].sort(), [files, binaries]);
  const rows = useMemo<Row[]>(() => {
    const filled = (p: string) => isBinary(p) || !!files[p].trim();
    const note = (p: string) => (isBinary(p) ? "图片" : filled(p) ? files[p].trim().split("\n").length + " 行" : "空");
    const file = (p: string, depth: number, label: string): Row => ({
      kind: "file", path: p, depth, label, note: note(p), empty: !filled(p),
    });
    const q = query.trim().toLowerCase();
    if (q) return paths.filter((p) => p.toLowerCase().includes(q)).map((p) => file(p, 0, p));
    const out: Row[] = [];
    const seen = new Set<string>();
    // 根目录的文件在前，子目录在后
    for (const p of [...paths.filter((p) => !p.includes("/")), ...paths.filter((p) => p.includes("/"))]) {
      const parts = p.split("/");
      let hidden = false;
      for (let k = 0; k < parts.length - 1 && !hidden; k++) {
        const dir = parts.slice(0, k + 1).join("/") + "/";
        if (!seen.has(dir)) {
          seen.add(dir);
          const n = paths.filter((x) => x.startsWith(dir)).length;
          out.push({ kind: "dir", dir, depth: k, label: parts[k] + "/", note: n + " 个", shut: shut.has(dir) });
        }
        hidden = shut.has(dir);
      }
      if (!hidden) out.push(file(p, parts.length - 1, parts[parts.length - 1]));
    }
    return out;
  }, [paths, files, query, shut]);

  function togglePicker(next: boolean) {
    setOpen(next);
    setAdding(null);
    if (next) {
      setQuery("");
      setActive(Math.max(0, rows.findIndex((r) => r.kind === "file" && r.path === current)));
    }
  }
  function pick(row?: Row) {
    if (!row) return;
    if (row.kind === "dir") {
      const next = new Set(shut);
      next.has(row.dir) ? next.delete(row.dir) : next.add(row.dir);
      setShut(next);
    } else {
      setCurrent(row.path);
      togglePicker(false);
      pickerButton.current?.focus();
    }
  }
  function addFile() {
    const p = (adding ?? "").trim().replace(/^\/+/, "");
    if (!p) return setAdding(null);
    if (p.endsWith("/") || p.split("/").some((seg) => !seg || seg.startsWith("."))) return toast("路径不合法");
    if (isBinary(p)) return toast("这里只能新建文本文件");
    if (!(p in files)) setFiles({ ...files, [p]: "" });
    setCurrent(p);
    togglePicker(false);
  }
  // 点在下拉外面就关掉
  useEffect(() => {
    if (!open) return;
    const close = (e: MouseEvent) => {
      if (picker.current && !e.composedPath().includes(picker.current)) togglePicker(false);
    };
    document.addEventListener("click", close);
    return () => document.removeEventListener("click", close);
  }, [open]);

  // ================= 角色列表 =================
  if (!editing) {
    return (
      <div id="role-list">
        <header>
          <h2 className="h">ROLES</h2>
          <p>每个角色是数据目录里的一个文件夹，直接编辑里面的文件。</p>
        </header>
        <ul className="roles">
          {roles.map((r) => (
            <li key={r.slug}>
              <span className="av">{r.name.slice(0, 1)}</span>
              <div>
                <b>{r.name}</b>
                <small>roles/{r.slug}{r.slug === slug && " · 当前"}</small>
              </div>
              {r.slug !== slug && (
                <button className="btn" disabled={busy} onClick={() => onSwitch(r.slug)}>对话</button>
              )}
              <button className="btn" onClick={() => openRole(r.slug)}>编辑</button>
              <button
                className={armed === r.slug ? "btn warn" : "btn"}
                disabled={roles.length < 2 || busy}
                onClick={() => arm(r.slug, () => remove(r.slug))}
              >
                {armed === r.slug ? "确认删除" : "删除"}
              </button>
            </li>
          ))}
        </ul>
        <div className="row" style={{ marginTop: 14 }}>
          <div>
            <b>添加角色</b>
            <small>新建目录并填入模板。删除的角色会移到废纸篓，对话记录保留。</small>
          </div>
          <button className="btn ink" onClick={openNew}>新建</button>
        </div>
      </div>
    );
  }

  // ================= 文件编辑 =================
  const binary = isBinary(current);
  const cut = current.lastIndexOf("/");
  const title = (isNew ? newName.trim() : nameOf(files) || editing.slug) || "未命名";
  const shownSlug = isNew ? newSlug || "…" : editing.slug;

  return (
    <div
      id="role-edit"
      onKeyDown={(e) => {
        if ((e.metaKey || e.ctrlKey) && e.key === "s") {
          e.preventDefault();
          save();
        }
      }}
    >
      <div className="re-head">
        <button
          className={armed === "back" ? "btn warn" : "btn"}
          onClick={() => (dirty.length && !isNew ? arm("back", () => setEditing(null)) : setEditing(null))}
        >
          {armed === "back" ? "放弃修改？" : "← 角色"}
        </button>
        <div className="re-title">
          <b className={dirty.length && !isNew ? "dirty" : ""}>{title}</b>
          <span className="mono">{isNew ? "NEW" : "EDIT"} · roles/{shownSlug}/{current}</span>
        </div>
        <button className="btn pri" disabled={saving} onClick={save}>{isNew ? "创建" : "保存"}</button>
      </div>

      {isNew && (
        <div className="re-new">
          <div className="field">
            <label htmlFor="name">名字</label>
            <div className="in">
              <input
                id="name"
                value={newName}
                placeholder="比如：凛"
                onChange={(e) => {
                  setNewName(e.target.value);
                  // 名字同步写进 role.json。按 JSON 改，名字里有引号也不会写坏；文件本身写坏了就不动，让用户自己改
                  let json = files["role.json"] ?? "";
                  try {
                    json = JSON.stringify({ ...JSON.parse(json || "{}"), name: e.target.value.trim() }, null, 2) + "\n";
                  } catch {
                    // 保持原样
                  }
                  setFiles({ ...files, "role.json": json });
                }}
              />
            </div>
          </div>
          <div className={slugBad ? "field bad" : "field"}>
            <label htmlFor="slug">目录名</label>
            <div className="in">
              <input id="slug" value={newSlug} placeholder="rin" onChange={(e) => {setRestore(false); setNewSlug(e.target.value);}} />
              <label><input type="checkbox" checked={restore} onChange={(e) => setRestore(e.target.checked)} /> 恢复同目录名角色的对话、记忆和定时任务</label>
            </div>
            <span className="err">只能用小写字母、数字和连字符</span>
          </div>
        </div>
      )}

      <div
        className="fp"
        ref={picker}
        onKeyDown={(e) => {
          if (!open || adding !== null) return;
          if (e.key === "Escape") {
            e.stopPropagation(); // 只关下拉，不关设置窗口
            togglePicker(false);
            pickerButton.current?.focus();
          } else if (e.key === "ArrowDown" || e.key === "ArrowUp") {
            e.preventDefault();
            const step = e.key === "ArrowDown" ? 1 : -1;
            const next = (active + step + rows.length) % Math.max(1, rows.length);
            setActive(next);
            picker.current?.querySelectorAll("#fp-list > li")[next]?.scrollIntoView({ block: "nearest" });
          } else if (e.key === "Enter" && !e.nativeEvent.isComposing && e.keyCode !== 229) {
            e.preventDefault();
            pick(rows[active]);
          }
        }}
      >
        <button
          ref={pickerButton}
          type="button"
          className={!binary && !(files[current] ?? "").trim() ? "fp-btn empty" : "fp-btn"}
          aria-haspopup="listbox"
          aria-expanded={open}
          aria-label="选择文件"
          onClick={() => togglePicker(!open)}
        >
          <i />
          <span className="fp-path">
            <span className="fp-dir">{current.slice(0, cut + 1)}</span>
            <b className="fp-name">{current.slice(cut + 1)}</b>
          </span>
          <span className="fp-count mono">{paths.length} 个文件</span>
          <svg width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2.4" strokeLinecap="round" strokeLinejoin="round" aria-hidden="true">
            <path d="M6 9l6 6 6-6" />
          </svg>
        </button>
        {open && (
          <div className="fp-pop">
            <input
              id="fp-q"
              autoFocus
              value={query}
              aria-label="筛选文件"
              placeholder="筛选文件…"
              autoComplete="off"
              spellCheck={false}
              onChange={(e) => {
                setQuery(e.target.value);
                setActive(0);
              }}
            />
            <ul id="fp-list" className="scroll" role="listbox" aria-label="角色目录里的文件">
              {rows.length === 0 && <li className="none"><i /><span>没有匹配的文件</span><small /></li>}
              {rows.map((r, i) => {
                const selected = r.kind === "file" && r.path === current;
                const cls = [
                  r.kind === "dir" ? (r.shut ? "dir shut" : "dir") : r.empty ? "file empty" : "file",
                  i === active ? "on" : "",
                ].join(" ");
                return (
                  <li
                    key={r.kind === "dir" ? r.dir : r.path}
                    className={cls}
                    role={r.kind === "file" ? "option" : undefined}
                    aria-selected={r.kind === "file" ? selected : undefined}
                    style={{ paddingLeft: 12 + r.depth * 18 }}
                    onClick={() => pick(r)}
                  >
                    <i />
                    <span>{r.label}</span>
                    <small>{r.note}</small>
                  </li>
                );
              })}
            </ul>
            <div className="fp-foot">
              {adding === null ? (
                <>
                  <button className="btn" type="button" onClick={() => setAdding("")}>新建文件</button>
                  <span className="mono">↑↓ 选择　⏎ 打开</span>
                </>
              ) : (
                <>
                  <input
                    autoFocus
                    value={adding}
                    aria-label="新文件的路径"
                    placeholder="可以带子目录，比如 research/07_notes.md"
                    spellCheck={false}
                    onChange={(e) => setAdding(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.nativeEvent.isComposing && e.keyCode !== 229) addFile();
                      if (e.key === "Escape") {
                        e.stopPropagation();
                        setAdding(null);
                      }
                    }}
                  />
                  <button className="btn ink" type="button" onClick={addFile}>添加</button>
                </>
              )}
            </div>
          </div>
        )}
      </div>

      <div className="re-body">
        <label htmlFor="editor" className="sr">文件内容</label>
        <textarea
          id="editor"
          className="scroll"
          spellCheck={false}
          readOnly={binary}
          placeholder={binary ? "图片文件：在右侧预览" : ""}
          value={binary ? "" : files[current] ?? ""}
          onChange={(e) => setFiles({ ...files, [current]: e.target.value })}
        />
        <aside className="re-side scroll" aria-label="立绘与检查清单">
          <div className="mini-slab">
            {avatar ? (
              <img src={avatar} alt="立绘" />
            ) : (
              <svg viewBox="0 0 92 62" aria-hidden="true">
                <rect x="18" y="8" width="22" height="22" rx="3" fill="#F6F6F2" />
                <rect x="52" y="8" width="22" height="22" rx="3" fill="#F6F6F2" />
                <circle cx="29" cy="19" r="3" fill="var(--red)" />
                <circle cx="63" cy="19" r="3" fill="var(--red)" />
                <circle cx="38" cy="48" r="2.6" fill="#F6F6F2" />
                <circle cx="46" cy="48" r="2.6" fill="#F6F6F2" />
                <circle cx="54" cy="48" r="2.6" fill="#F6F6F2" />
              </svg>
            )}
          </div>
          {/* 立绘存在角色目录里，所以要先有目录：新建时创建之后才能设 */}
          {editing.mode === "edit" && (
            <>
              <select className="re-art-file" aria-label="存成哪一张" value={artFile} onChange={(e) => setArtFile(e.target.value)}>
                {ART_FILES.map(([file, label]) => <option key={file} value={file}>{label}{binaries.includes(file) && file.startsWith("refs/") ? " ✓" : ""}</option>)}
              </select>
              {artFile.startsWith("sprites/") && <div className="field">
                <label htmlFor="skin-name">皮肤目录（留空为默认，新皮肤先存 idle.png）</label>
                <input id="skin-name" list="skin-names" value={skinName} maxLength={64}
                  onChange={(e) => { if (/^[a-zA-Z0-9_-]*$/.test(e.target.value)) setSkinName(e.target.value); }} />
                <datalist id="skin-names">{[...new Set(binaries.filter((p) => p.startsWith("skins/")).map((p) => p.split("/")[1]))].map((id) => <option key={id} value={id} />)}</datalist>
              </div>}
              <div className="re-art">
                <button className="btn" onClick={() => upload.current?.click()}>上传</button>
                <button className="btn ink" disabled={drawing} onClick={() => setArtPrompt(artPrompt === null ? "" : null)}>
                  {drawing ? "生成中…" : "生成"}
                </button>
                <input
                  ref={upload}
                  type="file"
                  accept="image/png"
                  hidden
                  onChange={async (e) => {
                    const file = e.target.files?.[0];
                    e.target.value = "";
                    if (!file) return;
                    if (file.size > MAX_IMAGE_BYTES) return toast("图片超过 10 MB");
                    saveAvatar(editing.slug, artTarget, new Uint8Array(await file.arrayBuffer())).catch(fail);
                  }}
                />
              </div>
              {artPrompt !== null && (
                <form className="field" onSubmit={(e) => { e.preventDefault(); draw(editing.slug); }}>
                  {canUseIdle && <label><input type="checkbox" checked={useIdle} onChange={(e) => setUseIdle(e.target.checked)} /> 将 idle.png 发给当前生图服务作为参考图（可能为云端）</label>}
                  <textarea
                    autoFocus
                    rows={3}
                    value={artPrompt}
                    aria-label="立绘的提示词"
                    placeholder="用英文描述她的样子，回车开始画，约 30 秒"
                    onChange={(e) => setArtPrompt(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                        e.preventDefault();
                        draw(editing.slug);
                      }
                    }}
                  />
                  <button type="submit" className="btn" disabled={drawing || !artPrompt.trim()}>生成并保存</button>
                </form>
              )}
            </>
          )}
          <div className="score">
            <span className="mono">CHECKS</span>
            <b>{checks.filter((c) => c.ok).length} / {checks.length}</b>
          </div>
          <ul className="checks">
            {checks.map((c) => (
              <li key={c.key} className={c.ok ? "ok" : ""}><span>{c.text}</span></li>
            ))}
          </ul>
        </aside>
      </div>
    </div>
  );
}
