// 角色目录里的文件：新建时的模板，和编辑器右侧的检查清单。纯函数，不碰界面。

export type Files = Record<string, string>;

const RESEARCH = ["01_language", "02_dialogue", "03_decisions", "04_emotions", "05_relationships", "06_growth"];

/** 图片不在文本框里编辑 */
export const isBinary = (path: string) => /\.(png|jpe?g|webp|gif)$/i.test(path);

const PROMPT_TEMPLATE = `# 

## Language
- Always reply in **Chinese (中文)**. The instructions below are in English; your replies never are.

## 1. Who you are
(One paragraph, 120-200 words: what kind of person, what she cares about and why, how she treats people.)

## 2. Relationship with the user
(Who the user is to her, how she addresses them, how trust and closeness show.)

## 3. How you decide
(4-6 tendencies, each with its reason: "You don't ..., because ...")

## 4. How you speak
(Sentence length, acknowledgements, signature habits and how often, how care and displeasure come out. Name the Chinese forms she uses.)

## 5. Example dialogue
(8-12 exchanges in Chinese: small talk / doing a task / refusing the user / being pushed out of character / the user feeling low)

## 6. When doing tasks
(Content accurate and complete; the wrapper stays in her voice.)

## 7. Memory
- When memory conflicts with the stance above, the stance wins.
- Stay consistent with what you have said about yourself.
- If asked about your past, answer in a sentence or two. Do not invent details.
`;

/** 新建角色时填进去的文件，结构按角色还原 skill v4：说明用英文，示例对话和台词用中文 */
export const newRoleFiles = (): Files => ({
  "role.json": '{\n  "name": "",\n  "description": ""\n}\n',
  "prompt.md": PROMPT_TEMPLATE,
  "character_bible.md":
    "# Character Bible\n\n## Origin\n\n## Core traits\n\n### Relationship with the user（与用户的关系）\n\n### Hard limits（底线）\n1. \n",
  "voice_samples.jsonl": "",
  "decision_cases.jsonl": "",
  ...Object.fromEntries(RESEARCH.map((f) => [`research/${f}.md`, "## Traits\n\n## With the user\n\n## Canon basis\n"])),
});

/** role.json 里的名字；读不出来返回空串 */
export function nameOf(files: Files): string {
  try {
    const name = JSON.parse(files["role.json"] ?? "").name;
    return typeof name === "string" ? name.trim() : "";
  } catch {
    return "";
  }
}

const PROMPT_BUDGET = 1500;
const MAX_RULES = 10;
const MAX_RULE_CHARS = 200;

export interface Check {
  key: string;
  ok: boolean;
  text: string;
}

/** 按角色还原 skill 的完成标准检查。没过的项不妨碍保存。 */
export function check(files: Files): Check[] {
  const get = (p: string) => files[p] ?? "";
  const prompt = get("prompt.md");
  const bible = get("character_bible.md");
  // 标题、模板里的括号提示、示例对话都不算人设正文
  const body = prompt
    .replace(/## 5\. (?:示例对话|Example dialogue)[\s\S]*?(?=\n## |$)/, "")
    .replace(/^(?:[（(].*[）)]|#.*)$/gm, "");
  // 估算 token：中日韩文字一个算一个，其余按四个字符一个
  const cjk = (body.match(/[\u3400-\u9fff]/g) ?? []).length;
  const tokens = cjk + Math.ceil((body.replace(/\s+/g, " ").length - cjk) / 4);
  // 底线的取法要和后端判定时一致：标题含「底线」的小节下的列表项
  const rules: string[] = [];
  let inside = false;
  for (const raw of bible.split("\n")) {
    const line = raw.trim();
    if (line.startsWith("#")) inside = line.includes("底线");
    else if (inside) {
      const m = line.match(/^(?:[-*]|\d+\.)\s+(.+)/);
      if (m) rules.push(m[1]);
    }
  }
  const count = (p: string, re: RegExp) => (get(p).match(re) ?? []).length;
  const dialogs = count("prompt.md", /^(?:用户|User)[：:]/gm);
  const research = Object.keys(files).filter(
    (p) => /^research\/.+\.md$/.test(p) && files[p].replace(/^#.*$/gm, "").trim(),
  ).length;
  const cases = count("decision_cases.jsonl", /^\s*\{/gm);
  const pos = count("voice_samples.jsonl", /"polarity":\s*"positive"/g);
  const neg = count("voice_samples.jsonl", /"polarity":\s*"negative"/g);
  return [
    { key: "name", ok: !!nameOf(files), text: "role.json 里填了名字" },
    {
      key: "length",
      ok: tokens >= 50 && tokens <= PROMPT_BUDGET,
      text: `人设约 ${tokens} / ${PROMPT_BUDGET} token（不含示例对话）`,
    },
    { key: "dialogs", ok: dialogs >= 6, text: `示例对话 ${dialogs} / 6 段` },
    {
      key: "relation",
      ok: /(?:[和与]用户的关系|Relationship with the user)[^\n]*\n+\s*[^\s#（(]/.test(prompt + "\n" + bible),
      text: "写了和用户的关系",
    },
    {
      key: "rules",
      ok: rules.length >= 1 && rules.length <= MAX_RULES && rules.every((r) => r.length <= MAX_RULE_CHARS),
      text: `底线 ${rules.length} / ${MAX_RULES} 条，每条不超过 ${MAX_RULE_CHARS} 个字符`,
    },
    { key: "voice", ok: pos >= 30 && neg >= 10, text: `台词 正例 ${pos} / 30，反例 ${neg} / 10` },
    { key: "cases", ok: cases >= 50, text: `决策样本 ${cases} / 50 条` },
    { key: "research", ok: research === 6, text: `六维研究 ${research} / 6 个维度有内容` },
  ];
}
