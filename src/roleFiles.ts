import PROMPT_TEMPLATE from "../prompts/roles/new.md?raw";
import bible from "../prompts/roles/bible.md?raw";
import research from "../prompts/roles/research.md?raw";

// 角色目录里的文件：新建时的模板，和编辑器右侧的检查清单。纯函数，不碰界面。

export type Files = Record<string, string>;

const RESEARCH = ["01_language", "02_dialogue", "03_decisions", "04_emotions", "05_relationships", "06_growth"];

/** 图片不在文本框里编辑 */
export const isBinary = (path: string) => /\.(png|jpe?g|webp|gif)$/i.test(path);

/** 新建角色时填进去的文件，结构按角色还原 skill v4：说明用英文，示例对话和台词用中文 */
export const newRoleFiles = (): Files => ({
  "role.json": '{\n  "name": "",\n  "description": ""\n}\n',
  "prompt.md": PROMPT_TEMPLATE,
  "character_bible.md": bible,
  "voice_samples.jsonl": "",
  "decision_cases.jsonl": "",
  ...Object.fromEntries(RESEARCH.map((f) => [`research/${f}.md`, research])),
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
export interface Check {
  key: string;
  ok: boolean;
  text: string;
}

/** 按角色还原 skill 的完成标准检查。没过的项不妨碍保存。 */
export function check(files: Files, binaries: string[] = []): Check[] {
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
  const count = (p: string, re: RegExp) => (get(p).match(re) ?? []).length;
  const dialogs = count("prompt.md", /^(?:用户|User)[：:]/gm);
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
    { key: "pictures", ok: /^#+ .*Pictures.*\n\s*[^\s#]/m.test(prompt), text: "Pictures 小节写了外貌" },
    { key: "refs", ok: binaries.some((p) => /^refs\/(?:private\/[1-8]|(?:(?:identity|daily|classic|illustration)\/)?[1-4])\.png$/.test(p)), text: "至少提供一张角色参考图" },
    { key: "voice", ok: pos >= 30 && neg >= 10, text: `台词 正例 ${pos} / 30，反例 ${neg} / 10` },
  ];
}
