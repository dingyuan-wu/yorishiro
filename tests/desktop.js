(async () => {
  const find = (selector) => document.querySelector(selector);
  const wait = async (check, label) => {
    const until = Date.now() + 12000;
    while (!(await check())) {
      if (Date.now() > until) throw Error(label + " " + (find(".err-line")?.textContent ?? ""));
      await new Promise((resolve) => setTimeout(resolve, 50));
    }
  };
  const input = (text) => {
    const el = find("#input");
    Object.getOwnPropertyDescriptor(HTMLTextAreaElement.prototype, "value").set.call(el, text);
    el.dispatchEvent(new Event("input", { bubbles: true }));
  };
  const send = async (text) => {
    input(text);
    await wait(() => find("#input").value === text && find('[aria-label="发送"]'), "composer");
    find('[aria-label="发送"]').click();
    await wait(() => find("#input").value === "", "submit");
  };
  const role = (name) => [...document.querySelectorAll(".roster .who b")].find((el) => el.textContent === name)?.closest("button");
  const select = async (name) => {
    role(name).click();
    await wait(() => role(name).getAttribute("aria-current") === "true", name);
  };
  await wait(() => role("Alpha") && role("Beta"), "roles");
  await select("Alpha");
  if ((await (await fetch("/phase")).text()) === "restart") {
    await wait(() => find(".fail-strip")?.textContent.includes("结果未知"), "interrupted job");
    await wait(() => {
      const log = find("#log");
      log.scrollTop = 0;
      log.dispatchEvent(new Event("scroll"));
      find(".msg-img.folded")?.click();
      return find(".msg-img img")?.naturalWidth;
    }, "stored image");
    if (find(".card") || find(".img-pending")) throw Error("stale pending job");
    return "passed";
  }
  const reloaded = sessionStorage.getItem("awaiting-confirmation");
  if (!reloaded) {
    input("草稿");
    await select("Beta");
    await wait(() => !find("#input").value, "draft isolation");
    find(".bar .sub").click();
    await wait(() => find(".bar .sub").getAttribute("aria-pressed") === "true", "chat only");
    const formulaLoaded = () => performance.getEntriesByType("resource").some((r) => /Formula-.*\.js/.test(r.name));
    if (formulaLoaded()) throw Error("formula loaded before first use");
    await send("今天想和你聊聊最近的见闻");
    await wait(() => find(".msg.her")?.textContent.includes("早安回复"), "chat");
    await wait(() => find(".msg.her .katex") && formulaLoaded(), "lazy formula rendering");
    for (const text of ["再说一句", "接着聊"]) {
      await wait(() => !find(".stop"), "ready");
      await send(text);
      await wait(() => !find(".stop") && document.querySelectorAll(".msg.her").length >= (text === "再说一句" ? 2 : 3), text);
    }
    await wait(() => find(".ctx button:not(:disabled)"), "compact enabled");
    find(".ctx button").click();
    await wait(() => find('.maintenance[data-stage="generating"] progress'), "compact progress");
    await select("Alpha");
    await wait(() => !find(".maintenance"), "isolated progress");
    await select("Beta");
    await wait(() => find(".maintenance time"), "restore progress");
    await wait(() => find('.maintenance[data-stage="done"]')?.textContent.includes("2 / 2"), "compact done");
    find(".bar .sub").click();
    input("@旁白 测试草稿");
    await wait(() => find(".draft-mode input"), "draft switch");
    find(".draft-mode input").click();
    await wait(() => find("#input").value === "@旁白 /prompt 测试草稿", "draft prefix");
    await send(find("#input").value);
    await wait(() => !find(".stop") && document.querySelectorAll(".draft-actions button").length === 2, "two drafts");
    if (find(".card") || find(".jobs details")) throw Error("draft started a job");
    document.querySelectorAll(".draft-actions button")[1].click();
    await wait(() => find(".card textarea")?.value === "Snowy garden", "review selected draft");
    [...document.querySelectorAll(".card button")].find(b => b.textContent === "取消").click();
    await wait(() => !find(".card") && !find(".jobs details"), "cancel draft");
    await select("Alpha");
    await wait(() => find("#input").value === "草稿", "draft restoration");
  }
  for (const action of ["done", "cancel", "restart"]) {
    if (!reloaded || action !== "done") await send("画图 " + action);
    await wait(() => find(".card [data-confirm]") && !find(".stop"), "confirmation " + action);
    if (!reloaded && action === "done") {
      sessionStorage.setItem("awaiting-confirmation", "1");
      location.reload();
      return new Promise(() => {});
    }
    const picker = find('[aria-label="角色参考图组合"]');
    if (picker?.value !== "日常") throw Error("wrong initial reference group");
    if (action === "done") {
      picker.value = "私密";
      picker.dispatchEvent(new Event("change", { bubbles: true }));
      await wait(() => find(".card")?.textContent.includes("仅本次使用"), "private warning");
    }
    find(".card [data-confirm]").click();
    if (action === "done") {
      await wait(() => find(".msg-img img")?.naturalWidth, "generated image");
    } else {
      await wait(() => find(".jobs details button"), "running");
      await wait(async () => (await (await fetch("/started")).text()) === action, "image service " + action);
      if (action === "restart") return "kill";
      find(".jobs details summary").click();
      find(".jobs details button").click();
      await wait(() => !find(".jobs details") && !find(".img-pending"), "cancel");
    }
  }
})()
  .then((result) => fetch("/result", { method: "POST", body: result }))
  .catch((error) => fetch("/result", { method: "POST", body: "FAIL " + error.message }));
