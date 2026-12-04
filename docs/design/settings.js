// 三版设置页共用的交互。都是演示：不读写真实配置。
(() => {
  const all = (s, f) => document.querySelectorAll(s).forEach(f);
  const saved = document.querySelector("#saved");
  let savedTimer;
  function flash() {
    if (!saved) return;
    saved.classList.add("on");
    clearTimeout(savedTimer);
    savedTimer = setTimeout(() => saved.classList.remove("on"), 1400);
  }

  // 开关
  all("[data-switch]", (b) => b.addEventListener("click", () => {
    b.setAttribute("aria-pressed", String(b.getAttribute("aria-pressed") !== "true"));
    flash();
  }));

  // 单选组（分段控件、色板）：同一个 data-group 里只亮一个
  all("[data-group] button", (b) => b.addEventListener("click", () => {
    const g = b.closest("[data-group]");
    g.querySelectorAll("button").forEach((x) => x.setAttribute("aria-pressed", String(x === b)));
    if (b.dataset.accent) document.documentElement.style.setProperty("--red", b.dataset.accent);
    if (g.dataset.group !== "nav") flash();
  }));

  // 分类切换：data-nav="x" 显示 data-pane="x"
  all("[data-nav]", (b) => b.addEventListener("click", () => {
    all("[data-nav]", (x) => x.setAttribute("aria-pressed", String(x === b)));
    all("[data-pane]", (p) => (p.hidden = p.dataset.pane !== b.dataset.nav));
  }));

  // 滑杆读数
  all("[data-range]", (r) => {
    const out = document.querySelector(`[data-out="${r.dataset.range}"]`);
    // 刻度条版本（.meter）：--f 是当前值的位置，--d 是默认值的位置，都是 0..1
    const meter = r.closest(".meter");
    const reset = document.querySelector(`[data-reset="${r.dataset.range}"]`);
    const frac = (v) => (v - r.min) / (r.max - r.min);
    if (meter && r.dataset.default) meter.style.setProperty("--d", frac(r.dataset.default));
    const show = () => {
      if (out) out.textContent = r.value;
      if (meter) meter.style.setProperty("--f", frac(r.value));
      if (reset) reset.hidden = r.value === r.dataset.default;
    };
    if (reset) reset.addEventListener("click", () => { r.value = r.dataset.default; show(); flash(); });
    r.addEventListener("input", show);
    r.addEventListener("change", flash);
    show();
  });

  // 文本框改完即保存
  all(".field input", (i) => i.addEventListener("change", flash));

  // 显示 / 隐藏密钥
  all("[data-reveal]", (b) => b.addEventListener("click", () => {
    const i = b.parentElement.querySelector("input");
    i.type = i.type === "password" ? "text" : "password";
    b.textContent = i.type === "password" ? "显示" : "隐藏";
  }));

  // 测试连接（假的）
  all("[data-test]", (b) => b.addEventListener("click", () => {
    const out = document.querySelector("[data-test-out]");
    b.disabled = true;
    out.innerHTML = '<i class="led on"></i> 连接中…';
    setTimeout(() => { b.disabled = false; out.innerHTML = '<i class="led" style="background:var(--ink)"></i> 已连通'; }, 900);
  }));

  // 生图服务启停（假的）
  all("[data-svc]", (b) => b.addEventListener("click", () => {
    const led = document.querySelector("[data-svc-led]"), text = document.querySelector("[data-svc-text]");
    const on = !led.classList.contains("on");
    led.classList.toggle("on", on);
    text.textContent = on ? "运行中" : "已停止";
    b.textContent = on ? "停止" : "启动";
  }));
})();
