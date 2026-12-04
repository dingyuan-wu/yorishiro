// 三版设计稿共用的行为：立绘显隐、视线跟随、戳一下的反应、发消息时的状态变化。
// 外观全在各自的 HTML/CSS 里，这里只改 #stage 上的 data-mood / data-portrait 和 --lx/--ly。
(() => {
  const $ = (s) => document.querySelector(s);
  const stage = $("#stage"), portrait = $("#portrait"), bubble = $("#bubble");
  const log = $("#log"), input = $("#input"), moodEl = $("#mood");
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

  const MOODS = { idle: "平静", listen: "在听", think: "在想", talk: "说话中", poke: "不耐烦", pleased: "还行" };
  let mood = "idle", busy = false, moodTimer, sayTimer;

  function setMood(m, backAfter) {
    clearTimeout(moodTimer);
    mood = m;
    stage.dataset.mood = m;
    if (moodEl) moodEl.textContent = MOODS[m];
    if (m === "think") look(-0.6, -0.8);
    if (m === "talk") look(0, 0.1);
    if (m === "listen") lookAtEl(input);
    if (backAfter) moodTimer = setTimeout(() => setMood("idle"), backAfter);
  }

  // ---- 视线：-1..1 的方向写进 CSS 变量，各版自己决定眼睛怎么动
  function look(x, y) {
    stage.style.setProperty("--lx", x.toFixed(3));
    stage.style.setProperty("--ly", y.toFixed(3));
  }
  function lookAt(px, py) {
    const r = portrait.getBoundingClientRect();
    if (!r.width) return;
    const dx = px - (r.left + r.width / 2), dy = py - (r.top + r.height * 0.4);
    const d = Math.hypot(dx, dy) || 1, k = Math.min(1, d / 280);
    look((dx / d) * k, (dy / d) * k);
  }
  function lookAtEl(el) {
    const r = el.getBoundingClientRect();
    lookAt(r.left + r.width / 2, r.top + r.height / 2);
  }
  addEventListener("pointermove", (e) => {
    if (mood === "idle" || mood === "pleased" || mood === "poke") lookAt(e.clientX, e.clientY);
  });
  document.addEventListener("pointerleave", () => look(0, 0));

  // ---- 立绘旁的一句话
  function say(text) {
    bubble.textContent = text;
    bubble.classList.add("on");
    clearTimeout(sayTimer);
    sayTimer = setTimeout(() => bubble.classList.remove("on"), 2400);
  }

  // ---- 戳一下
  const POKES = ["……干嘛。", "有事说事。", "再戳一下试试。", "行了，我在听。"];
  let pokes = 0;
  portrait.addEventListener("click", () => {
    if (busy) return;
    const line = POKES[pokes++ % POKES.length];
    say(line);
    setMood(pokes % POKES.length === 0 ? "pleased" : "poke", 1900);
    portrait.classList.remove("hit");
    void portrait.offsetWidth; // 重新触发动画
    portrait.classList.add("hit");
  });

  // ---- 立绘显隐
  function setPortrait(on) {
    stage.dataset.portrait = on ? "on" : "off";
    document.querySelectorAll("[data-toggle-portrait]").forEach((b) => {
      b.setAttribute("aria-pressed", String(on));
      const label = b.querySelector("[data-label]");
      if (label) label.textContent = on ? "隐藏立绘" : "显示立绘";
    });
    try { localStorage.setItem("yori-portrait", on ? "on" : "off"); } catch {}
  }
  document.querySelectorAll("[data-toggle-portrait]").forEach((b) =>
    b.addEventListener("click", () => setPortrait(stage.dataset.portrait !== "on")));
  addEventListener("keydown", (e) => {
    if ((e.metaKey || e.ctrlKey) && e.key === "\\") { e.preventDefault(); setPortrait(stage.dataset.portrait !== "on"); }
  });
  let saved = null;
  try { saved = localStorage.getItem("yori-portrait"); } catch {}
  setPortrait(saved !== "off");

  // ---- 对话
  function add(cls, text) {
    const el = document.createElement("div");
    el.className = "msg " + cls;
    el.textContent = text;
    log.appendChild(el);
    log.scrollTop = log.scrollHeight;
    return el;
  }
  const RULES = [
    [/你好|在吗|hi|hello/i, "在。说。"],
    [/谢谢|辛苦/, "嗯。下次早点说。"],
    [/累|困|烦/, "那就先停十分钟。事情不会跑，我帮你盯着。"],
    [/天气/, "我看不到窗外。你抬头看一眼比问我快。"],
    [/你是谁|AI|人工智能/i, "凛。是 AI，住在你电脑里的那种。"],
  ];
  const FALLBACK = ["知道了。我记下了。", "可以。还有别的吗——没有我就去办了。", "这事你上周也提过一次。这次是认真的？"];
  let fb = 0;
  const replyTo = (t) => (RULES.find(([re]) => re.test(t)) || [0, FALLBACK[fb++ % FALLBACK.length]])[1];

  async function respond(text, pause = 800) {
    busy = true;
    setMood("think");
    await sleep(pause);
    setMood("talk");
    const el = add("her", "");
    for (const ch of text) {
      el.textContent += ch;
      log.scrollTop = log.scrollHeight;
      await sleep(34);
    }
    busy = false;
    setMood("pleased", 1400);
  }

  let typingTimer;
  input.addEventListener("input", () => {
    if (busy) return;
    setMood("listen");
    clearTimeout(typingTimer);
    typingTimer = setTimeout(() => mood === "listen" && setMood("idle"), 1300);
  });
  $("#composer").addEventListener("submit", (e) => {
    e.preventDefault();
    const text = input.value.trim();
    if (!text || busy) return;
    input.value = "";
    clearTimeout(typingTimer);
    add("me", text);
    respond(replyTo(text));
  });

  // ---- 确认卡片与「不像她」
  document.querySelectorAll("[data-confirm]").forEach((b) =>
    b.addEventListener("click", () => {
      const card = b.closest("[data-card]");
      if (busy || card.dataset.state === "sent") return;
      card.dataset.state = "sent";
      b.textContent = "已发送";
      card.querySelectorAll("button").forEach((x) => (x.disabled = true));
      respond("发了。六个人都收到了。", 500);
    }));
  document.querySelectorAll("[data-unlike]").forEach((b) =>
    b.addEventListener("click", () => {
      if (busy) return;
      b.textContent = "已记录";
      b.disabled = true;
      say("……哪里不像？");
      setMood("poke", 1900);
    }));

  setMood("idle");
  log.scrollTop = log.scrollHeight;
})();
