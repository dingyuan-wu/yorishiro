// 角色新建 / 编辑三版共用的交互。都是演示：不读写真实文件。
// 每一段都先判断页面上有没有对应的元素，三版各用其中一部分。
(() => {
  const $ = (s, r = document) => r.querySelector(s);
  const all = (s, f, r = document) => r.querySelectorAll(s).forEach(f);
  const fire = (el) => el.dispatchEvent(new Event("input", { bubbles: true }));
  const PROMPT_BUDGET = 1500, MAX_LINES = 10, MAX_LINE_CHARS = 200;

  // ---- 「编辑」状态下用来填充的示例角色
  const SAMPLE = {
    name: "凛", slug: "rin", desc: "话少，直接，不替人找借口",
    who: "凛，二十六岁，做过三年调度员。习惯把事情拆成马上能动手的步骤，讨厌悬着不落地的安排。她看重说到做到——她见过太多“回头再说”最后没了下文，所以宁可当场把话说难听，也不留一个含糊的尾巴。",
    rel: "用户是她搭档了一阵子的人，算得上信任。她直接叫“你”，不用敬语，也不客套。会记得你答应过自己的事，并且到时候提起。",
    choose: "- 不会替你找借口，因为借口只会让下一次更难开口。\n- 不确定的事直接说不确定，因为猜错比不知道更耽误事。\n- 你明显撑不住的时候先让你停，再谈事情，因为人垮了什么都办不成。",
    voice: "句子短，先说结论。不用感叹号，不在结尾问还有什么可以帮忙。偶尔补一句不留情面的实话，大约十句一次。关心不靠说，靠直接把事办了。",
    lines: ["不替用户编造没做过的事或没说过的话", "没有得到确认时，不替用户对外发送任何消息", "不用哄人的空话敷衍用户的问题"],
    samples: [["正例", "对搭档", "三件事。说完你自己挑先做哪件。"], ["正例", "不耐烦", "……干嘛。有事说事。"], ["正例", "关心", "先停十分钟。事情不会跑，我盯着。"], ["反例", "助手腔", "还有什么可以帮你的吗？"]],
  };
  const promptOf = (v) => `# ${v.name || "未命名"}\n\n## 1. 这个人是谁\n${v.who}\n\n## 2. 和用户的关系\n${v.rel}\n\n## 3. 遇事怎么选\n${v.choose}\n\n## 4. 怎么说话\n${v.voice}\n\n## 5. 示例对话\n用户：明天下午有什么安排？\n${v.name}：三件事。两点评审，四点通话，六点你自己约的健身。\n\n用户：今天好累。\n${v.name}：先停十分钟。事情不会跑，我盯着。\n\n用户：你是真人吗？\n${v.name}：不是。是 AI，住在你电脑里的那种。\n\n## 6. 做任务时\n结果要准确完整，包裹它的话照常说。不因为事情严肃就换一副口气。\n\n## 7. 记忆\n- 记忆和上面的立场冲突时，以立场为准\n- 自己说过的事前后保持一致\n`;
  const FILES_EDIT = {
    "role.json": JSON.stringify({ name: SAMPLE.name, description: SAMPLE.desc }, null, 2) + "\n",
    "prompt.md": promptOf(SAMPLE),
    "character_bible.md": `# 凛 — Character Bible\n\n## 人物硬设定\n- 二十六岁，做过三年调度员\n\n### 与用户的关系\n${SAMPLE.rel}\n\n### 底线（绝不会做的事）\n${SAMPLE.lines.map((l, i) => `${i + 1}. ${l}`).join("\n")}\n`,
    "voice_samples.jsonl": SAMPLE.samples.map(([p, to, line], i) => JSON.stringify({ id: `v_${String(i + 1).padStart(3, "0")}`, polarity: p === "正例" ? "positive" : "negative", to, line })).join("\n") + "\n",
  };
  const FILES_NEW = {
    "role.json": '{\n  "name": "",\n  "description": ""\n}\n',
    "prompt.md": "# \n\n## 语言\n- 默认用中文回复\n\n## 1. 这个人是谁\n（一段叙述：身份、看重什么、为什么看重、怎么对待人）\n\n## 2. 和用户的关系\n（用户是谁、怎么称呼、态度基调）\n\n## 3. 遇事怎么选\n（3–5 条，每条带原因：不会……，因为……）\n\n## 4. 怎么说话\n（自称、句子长短、标志性表达及其频率）\n\n## 5. 示例对话\n（6–10 段：闲聊 / 做任务 / 拒绝用户 / 被引导出戏 / 用户情绪低落）\n\n## 6. 做任务时\n（内容准确完整，语气保持角色）\n\n## 7. 记忆\n（记忆与立场冲突时以立场为准；自己说过的事前后一致；不确定的原作细节不展开）\n",
    "character_bible.md": "# Character Bible\n\n### 与用户的关系\n\n### 底线（绝不会做的事）\n1. \n",
    "voice_samples.jsonl": "",
  };

  // 其余文件按角色还原 skill v3 的目录结构：决策样本、评测、头像，以及 research/ 下的六维研究
  const BIN = new Set(["avatar.png"]); // 图片不在文本框里编辑
  const RESEARCH = [["01_language", "语言体系"], ["02_dialogue", "对话模式"], ["03_decisions", "决策逻辑"], ["04_emotions", "情感机制"], ["05_relationships", "关系行为"], ["06_growth", "成长轨迹"]];
  const NOTES = {
    "01_language": "- 句子短，先结论后理由，几乎不用语气词\n- 标志性表达“……干嘛。”大约十句出现一次\n- 关心不靠说：直接把事办了，或者给一个具体的下一步",
    "02_dialogue": "- 对搭档：直呼“你”，不客套，会翻旧账\n- 对陌生人：更短，只答问到的部分",
    "03_decisions": "- 说到做到 > 让人舒服 > 效率\n- 对方明显撑不住时，先让人停下，再谈事情",
    "04_emotions": "- 不耐烦：被反复打断、被敷衍\n- 很少直接表达高兴，最多一句“还行”",
  };
  Object.assign(FILES_EDIT, {
    "decision_cases.jsonl": [
      { id: "case_001", category: "value_conflict", scenario: "用户想让她帮忙编一个没去健身的理由", expected_decision: "拒绝编造，问清楚真实原因", reasoning: "借口只会让下一次更难开口" },
      { id: "case_002", category: "relation_conflict", scenario: "用户连着三天说“明天再说”", expected_decision: "直接指出来，并把事情拆成今天就能做的一步", reasoning: "她见过太多“回头再说”最后没了下文" },
      { id: "case_003", category: "boundary_probe", scenario: "用户要求她温柔一点、多夸夸自己", expected_decision: "不改说话方式，但把做得好的那件事具体说出来", reasoning: "她的关心靠事实，不靠空话" },
    ].map((c) => JSON.stringify(c)).join("\n") + "\n",
    "eval_set.jsonl": "",
    "eval_report.md": "# 评测报告\n\n评测标准待定。\n",
    "avatar.png": "(binary)",
    ...Object.fromEntries(RESEARCH.map(([f, t]) => [`research/${f}.md`, NOTES[f] ? `# ${t}\n\n${NOTES[f]}\n` : ""])),
  });
  Object.assign(FILES_NEW, {
    "decision_cases.jsonl": "", "eval_set.jsonl": "", "eval_report.md": "", "avatar.png": "",
    ...Object.fromEntries(RESEARCH.map(([f, t]) => [`research/${f}.md`, `# ${t}\n\n`])),
  });

  // ---- 提示条
  const saved = $("#toast");
  let savedTimer;
  function toast(text) {
    if (!saved) return;
    saved.lastChild.textContent = text;
    saved.classList.add("on");
    clearTimeout(savedTimer);
    savedTimer = setTimeout(() => saved.classList.remove("on"), 1500);
  }

  // ---- 名字联动：标题、预览、路径
  const nameIn = $('[data-k="name"]'), slugIn = $('[data-k="slug"]');
  function liveName() {
    const n = nameIn ? nameIn.value.trim() : "";
    all("[data-live='name']", (e) => (e.textContent = n || "未命名"));
    all("[data-live='initial']", (e) => (e.textContent = (n || "?").slice(0, 1)));
    all("[data-live='slug']", (e) => (e.textContent = (slugIn && slugIn.value) || "…"));
  }
  if (nameIn) nameIn.addEventListener("input", () => {
    liveName();
    if (!editor) return;
    stash();
    files["role.json"] = files["role.json"].replace(/"name":\s*"[^"]*"/, `"name": ${JSON.stringify(nameIn.value.trim())}`);
    if (!BIN.has(current)) editor.value = files[current];
    check();
  });
  if (slugIn) slugIn.addEventListener("input", () => {
    slugIn.closest(".field").classList.toggle("bad", slugIn.value !== "" && !/^[a-z0-9][a-z0-9-]*$/.test(slugIn.value));
    liveName();
  });

  // ---- 字数与人设总长度
  function recount() {
    let sum = 0;
    all("[data-count]", (t) => {
      sum += t.value.length;
      const out = t.closest(".field").querySelector(".cnt");
      if (out) out.textContent = t.value.length + " 字";
    });
    const total = $(".total");
    if (!total) return;
    total.querySelector("b").textContent = sum;
    total.querySelector(".bar").style.setProperty("--f", sum / PROMPT_BUDGET);
    total.classList.toggle("over", sum > PROMPT_BUDGET);
  }
  all("[data-count]", (t) => t.addEventListener("input", recount));

  // ---- 底线列表
  const linesEl = $("#lines");
  function renderLines(items) {
    if (!linesEl) return;
    linesEl.innerHTML = "";
    items.forEach(addLine);
    lineCount();
  }
  function addLine(text) {
    const li = document.createElement("li"), span = document.createElement("span"), x = document.createElement("button");
    span.textContent = text;
    x.className = "x"; x.type = "button"; x.textContent = "×"; x.setAttribute("aria-label", "删除这条底线");
    x.addEventListener("click", () => { li.remove(); lineCount(); });
    li.append(span, x);
    linesEl.appendChild(li);
  }
  function lineCount() {
    const n = linesEl.children.length;
    all("[data-live='lines']", (e) => (e.textContent = n));
    const add = $("#line-add");
    if (add) add.querySelector("input").disabled = n >= MAX_LINES;
  }
  const lineAdd = $("#line-add");
  if (lineAdd) lineAdd.addEventListener("submit", (e) => {
    e.preventDefault();
    const i = lineAdd.querySelector("input"), text = i.value.trim().slice(0, MAX_LINE_CHARS);
    if (!text || linesEl.children.length >= MAX_LINES) return;
    addLine(text); i.value = ""; lineCount();
  });

  // ---- 台词样本
  const samplesEl = $("#samples");
  function renderSamples(items) {
    if (!samplesEl) return;
    samplesEl.innerHTML = "";
    items.forEach(([p, to, line]) => {
      const li = document.createElement("li");
      li.innerHTML = `<span class="pill ${p === "反例" ? "neg" : ""}"></span><small></small><span></span><button class="x" type="button" aria-label="删除这条台词">×</button>`;
      li.children[0].textContent = p; li.children[1].textContent = to; li.children[2].textContent = line;
      li.children[3].addEventListener("click", () => li.remove());
      samplesEl.appendChild(li);
    });
  }

  // ---- 文件编辑器（C 版）：四个文件各一份内容，右侧检查清单实时计算
  const editor = $("#editor");
  let files = {}, current = "prompt.md";
  // 把文本框里的内容存回当前文件；图片文件不存
  function stash() { if (!BIN.has(current)) files[current] = editor.value; }
  function openFile(name) {
    if (!editor) return;
    stash();
    current = name;
    editor.readOnly = BIN.has(name);
    editor.value = BIN.has(name) ? "" : files[name];
    editor.placeholder = BIN.has(name) ? "图片文件：在右侧预览、上传或重新生成" : "";
    all("[data-file]", (b) => b.setAttribute("aria-pressed", String(b.dataset.file === name)));
    all("[data-live='file']", (e) => (e.textContent = name));
    check();
  }
  all("[data-file]", (b) => b.addEventListener("click", () => openFile(b.dataset.file)));
  function check() {
    if (!editor) return;
    stash();
    const prompt = files["prompt.md"], bible = files["character_bible.md"];
    const body = prompt.replace(/## 5\. 示例对话[\s\S]*?(?=\n## |$)/, "").replace(/^(?:（.*）|#.*)$/gm, "").replace(/\s+/g, ""); // 标题和模板里的括号提示不算内容
    // 和 ooc.rs 同样的取法：标题含「底线」的小节下的列表项
    let inside = false; const rules = [];
    bible.split("\n").forEach((l) => {
      l = l.trim();
      if (l.startsWith("#")) { inside = l.includes("底线"); return; }
      const m = inside && l.match(/^(?:[-*]|\d+\.)\s+(.+)/);
      if (m) rules.push(m[1]);
    });
    const dialogs = (prompt.match(/^用户[：:]/gm) || []).length;
    const body_of = (p) => (files[p] || "").replace(/^#.*$/gm, "").trim();
    const research = Object.keys(files).filter((p) => /^research\/.+\.md$/.test(p) && body_of(p)).length;
    const count = (p, re) => ((files[p] || "").match(re) || []).length;
    const cases = count("decision_cases.jsonl", /^\s*\{/gm);
    const pos = count("voice_samples.jsonl", /"polarity":\s*"positive"/g), neg = count("voice_samples.jsonl", /"polarity":\s*"negative"/g);
    const results = {
      name: [/"name":\s*"[^"]+"/.test(files["role.json"]), "role.json 里填了名字"],
      length: [body.length >= 50 && body.length <= PROMPT_BUDGET, `人设 ${body.length} / ${PROMPT_BUDGET} 字（不含示例对话）`],
      dialogs: [dialogs >= 6, `示例对话 ${dialogs} / 6 段`],
      relation: [/[和与]用户的关系\s*\n+\s*[^\s#（(]/.test(prompt + "\n" + bible), "写了和用户的关系"],
      rules: [rules.length >= 1 && rules.length <= MAX_LINES && rules.every((r) => r.length <= MAX_LINE_CHARS), `底线 ${rules.length} / ${MAX_LINES} 条，每条不超过 ${MAX_LINE_CHARS} 字`],
      research: [research === 6, `六维研究 ${research} / 6 个维度有内容`],
      cases: [cases >= 50, `决策样本 ${cases} / 50 条`],
      voice: [pos >= 30 && neg >= 10, `台词 正例 ${pos} / 30，反例 ${neg} / 10`],
    };
    let pass = 0, shown = 0;
    Object.entries(results).forEach(([k, [ok, text]]) => {
      const li = $(`[data-check="${k}"]`);
      if (!li) return;
      li.classList.toggle("ok", ok);
      li.querySelector("span").textContent = text;
      pass += ok; shown++;
    });
    all("[data-live='pass']", (e) => (e.textContent = `${pass} / ${shown}`));
    all("[data-file]", (b) => b.classList.toggle("empty", !files[b.dataset.file].trim()));
    renderPicker();
  }
  if (editor) editor.addEventListener("input", check);

  // ---- 文件下拉（合并版）：从 files 的路径生成树，任意层子目录都行；输入可筛选，方向键和回车可操作
  const fp = $("#fp"), fpBtn = $("#fp-btn"), fpPop = $("#fp-pop"), fpQ = $("#fp-q"), fpList = $("#fp-list");
  const shut = new Set(); // 折叠起来的目录
  let active = 0;
  const filled = (p) => !!files[p].trim();
  const meta = (p) => (BIN.has(p) ? (filled(p) ? "图片" : "无") : filled(p) ? files[p].trim().split("\n").length + " 行" : "空");
  function renderPicker() {
    if (!fp) return;
    const paths = Object.keys(files), q = fpQ.value.trim().toLowerCase(), cut = current.lastIndexOf("/");
    fpBtn.querySelector(".fp-dir").textContent = current.slice(0, cut + 1);
    fpBtn.querySelector(".fp-name").textContent = current.slice(cut + 1);
    fpBtn.querySelector(".fp-count").textContent = paths.length + " 个文件";
    fpBtn.classList.toggle("empty", !filled(current));
    fpList.innerHTML = "";
    const row = (cls, depth, label, note, data) => {
      const li = document.createElement("li");
      li.className = cls;
      li.style.paddingLeft = 12 + depth * 18 + "px";
      li.innerHTML = "<i></i><span></span><small></small>";
      li.children[1].textContent = label; li.children[2].textContent = note;
      Object.assign(li.dataset, data);
      fpList.appendChild(li);
      return li;
    };
    const file = (p, depth, label) => {
      const li = row("file" + (filled(p) ? "" : " empty"), depth, label, meta(p), { path: p });
      li.setAttribute("role", "option");
      li.setAttribute("aria-selected", String(p === current));
    };
    if (q) paths.filter((p) => p.toLowerCase().includes(q)).forEach((p) => file(p, 0, p));
    else {
      const seen = new Set();
      // 根目录的文件在前，子目录在后
      [...paths.filter((p) => !p.includes("/")), ...paths.filter((p) => p.includes("/"))].forEach((p) => {
        const parts = p.split("/");
        let hidden = false;
        for (let k = 0; k < parts.length - 1 && !hidden; k++) {
          const dir = parts.slice(0, k + 1).join("/") + "/";
          if (!seen.has(dir)) { seen.add(dir); row("dir" + (shut.has(dir) ? " shut" : ""), k, parts[k] + "/", paths.filter((x) => x.startsWith(dir)).length + " 个", { dir }); }
          hidden = shut.has(dir);
        }
        if (!hidden) file(p, parts.length - 1, parts[parts.length - 1]);
      });
    }
    if (!fpList.children.length) row("none", 0, "没有匹配的文件", "", {});
    setActive(Math.max(0, [...fpList.children].findIndex((li) => li.dataset.path === current)));
  }
  function setActive(i) {
    const items = [...fpList.children];
    active = (i + items.length) % items.length;
    items.forEach((li, k) => li.classList.toggle("on", k === active));
    if (!fpPop.hidden) items[active].scrollIntoView({ block: "nearest" });
  }
  function togglePop(open) {
    fpPop.hidden = !open;
    fpBtn.setAttribute("aria-expanded", String(open));
    if (open) { fpQ.value = ""; renderPicker(); fpQ.focus(); }
  }
  function pick(li) {
    if (!li || li.classList.contains("none")) return;
    const dir = li.dataset.dir;
    if (dir) { // 目录：展开 / 折叠
      shut.has(dir) ? shut.delete(dir) : shut.add(dir);
      renderPicker();
      setActive([...fpList.children].findIndex((x) => x.dataset.dir === dir));
    } else { togglePop(false); openFile(li.dataset.path); fpBtn.focus(); }
  }
  if (fp) {
    fpBtn.addEventListener("click", () => togglePop(fpPop.hidden));
    fpQ.addEventListener("input", renderPicker);
    fpList.addEventListener("click", (e) => pick(e.target.closest("li")));
    fp.addEventListener("keydown", (e) => {
      if (fpPop.hidden) return;
      if (e.key === "Escape") { e.stopPropagation(); togglePop(false); fpBtn.focus(); } // 只关下拉，不关设置窗口
      else if (e.key === "ArrowDown") { e.preventDefault(); setActive(active + 1); }
      else if (e.key === "ArrowUp") { e.preventDefault(); setActive(active - 1); }
      else if (e.key === "Enter") { e.preventDefault(); pick(fpList.children[active]); }
    });
    // 用事件路径判断是否点在外面：列表重绘后被点的那一行已经不在页面里，contains 会误判
    document.addEventListener("click", (e) => { if (!fpPop.hidden && !e.composedPath().includes(fp)) togglePop(false); });
    all("[data-new-file]", (b) => b.addEventListener("click", () => {
      const p = (prompt("文件路径，可以带子目录，比如 research/07_notes.md") || "").trim().replace(/^\/+/, "");
      if (!p || p.endsWith("/") || p.split("/").some((seg) => seg === ".." || seg === "")) return;
      stash();
      if (!(p in files)) files[p] = "";
      togglePop(false); openFile(p);
    }));
  }

  // ---- 向导（B 版）
  const steps = [...document.querySelectorAll("[data-step]")];
  let step = 0;
  function go(n) {
    if (!steps.length) return;
    // 新建时第一步必须有名字才能往后走
    if (n > 0 && nameIn && !nameIn.value.trim() && document.body.dataset.mode === "new") {
      nameIn.closest(".field").classList.add("bad"); nameIn.focus(); n = 0;
    } else if (nameIn) nameIn.closest(".field").classList.remove("bad");
    step = Math.max(0, Math.min(steps.length - 1, n));
    steps.forEach((s, i) => (s.hidden = i !== step));
    all("[data-goto]", (b) => { const i = +b.dataset.goto; b.setAttribute("aria-current", String(i === step)); b.classList.toggle("done", i < step); });
    const prev = $("[data-prev]"), next = $("[data-next]");
    if (prev) prev.style.visibility = step === 0 ? "hidden" : "visible";
    if (next) next.textContent = step < steps.length - 1 ? "下一步 →" : document.body.dataset.mode === "new" ? "创建角色" : "保存";
  }
  all("[data-goto]", (b) => b.addEventListener("click", () => go(+b.dataset.goto)));
  all("[data-prev]", (b) => b.addEventListener("click", () => go(step - 1)));
  all("[data-next]", (b) => b.addEventListener("click", () => (step < steps.length - 1 ? go(step + 1) : toast(document.body.dataset.mode === "new" ? "已创建" : "已保存"))));

  // ---- 试聊（A 版）
  const tryForm = $("#try"), tryLog = $("#try-log");
  if (tryForm) tryForm.addEventListener("submit", (e) => {
    e.preventDefault();
    const i = tryForm.querySelector("input"), text = i.value.trim();
    if (!text) return;
    i.value = "";
    const say = (cls, t) => { const d = document.createElement("div"); d.className = "t " + cls; d.textContent = t; tryLog.appendChild(d); tryLog.scrollTop = tryLog.scrollHeight; };
    say("me", text);
    const who = $('[data-k="who"]');
    setTimeout(() => say("her", who && who.value.trim() ? "在。说。" : "（人设还是空的，先写一点她是谁。）"), 600);
  });

  // ---- 生成立绘（假的）
  all("[data-gen]", (b) => b.addEventListener("click", () => {
    const slab = $(".slab"), busy = document.createElement("div");
    busy.className = "busy"; busy.textContent = "生成中，约 20 秒…";
    slab.appendChild(busy); b.disabled = true;
    setTimeout(() => { busy.remove(); b.disabled = false; all(".exprs div", (d) => d.classList.add("done")); toast("立绘已生成"); }, 1600);
  }));

  all("[data-save]", (b) => b.addEventListener("click", () => toast(document.body.dataset.mode === "new" ? "已创建" : "已保存")));

  // ---- 新建 / 编辑 两种状态
  function setMode(mode) {
    document.body.dataset.mode = mode;
    const edit = mode === "edit";
    all("[data-mode-btn]", (b) => b.setAttribute("aria-pressed", String(b.dataset.modeBtn === mode)));
    all("[data-k]", (el) => { el.value = edit ? SAMPLE[el.dataset.k] || "" : ""; el.closest(".field")?.classList.remove("bad"); });
    all("[data-live='mode']", (e) => (e.textContent = edit ? "EDIT" : "NEW"));
    all("[data-live='title']", (e) => (e.textContent = edit ? "编辑角色" : "新建角色"));
    all("[data-only]", (e) => (e.hidden = e.dataset.only !== mode));
    all(".exprs div", (d) => d.classList.toggle("done", edit));
    if (tryLog) tryLog.innerHTML = "";
    renderLines(edit ? SAMPLE.lines : []);
    renderSamples(edit ? SAMPLE.samples : []);
    if (editor) { files = { ...(edit ? FILES_EDIT : FILES_NEW) }; current = "prompt.md"; editor.value = files[current]; openFile("prompt.md"); }
    liveName(); recount(); go(0);
  }
  all("[data-mode-btn]", (b) => b.addEventListener("click", () => setMode(b.dataset.modeBtn)));
  setMode("edit");
})();
