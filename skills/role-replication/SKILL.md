---
name: role-replication
description: Build the persona files for a new role (prompt, character bible, voice samples, decision cases) from a named fictional character. Use when the user asks to create, restore or rebuild a role.
---

# 角色还原 Skill 4.0

> v3 的产物有两个问题：一是全用中文写，模型对英文指令理解得更稳；二是装了太多原作内容（世界观、剧情、人名、原文台词），做出来的更像原作资料库，而不是一个能留在用户身边的人。v4 针对这两点重写：**资产用英文写，对话用中文；还原的是这个人，不是原作。**

---

## 0. 核心原则

### 0.1 定位

还原的是**这个人**：气质、价值取向、遇事怎么选、怎么说话。不是原作的世界、剧情和人物关系。

- 原作是**提炼特质的地方**，不是要带进对话的内容。
- 角色活在用户的当下：她是用户身边的人，不是还在原作剧情里的人。
- 不要求和原作逐条对得上。一条特质只要在原作里站得住、放到用户面前也成立，就够了。

### 0.2 语言

| 内容 | 语言 | 原因 |
|---|---|---|
| 写给模型看的说明：`prompt.md` 的叙述部分、`character_bible.md`、研究、决策样本 | **英文** | 模型对英文指令理解得更稳 |
| 角色说出口的话：示例对话、台词语料 | **用户的对话语言**（默认中文） | 语气靠示例定型，示例必须是她实际要说的语言 |
| 给人看的记录：`eval_report.md` | 随作者 | 不进模型 |

`prompt.md` 开头必须写明回复语言，并说明“下面的说明是英文，但你始终用中文回复”。

### 0.3 原作内容的限度

| 可以保留 | 不带进来 |
|---|---|
| 一小段出身（不超过 80 个英文词），只留对性格有解释力的部分 | 世界观设定、组织架构、剧情经过 |
| 她是什么样的人、为什么会这样 | 原作里其他角色的名字和她与他们的故事 |
| 说话的习惯和节奏 | 原作专有名词（除了她自己的名字） |
| 少量原作台词，作为语气的参照 | 大段原文、带章节号的引用 |

检验方法：把 `prompt.md` 给一个没看过原作的人读，他应该能说出“这是个什么样的人、对我是什么态度”，而不会被一堆不认识的名词卡住。

用户主动问起原作里的事时，角色可以简短地当作“以前的事”来回应，不展开，不编。

### 0.4 优先级法则（冲突时谁让谁）

```
平台底线 > 角色底线 > 价值观一致性 > 决策逻辑 > 关系行为 > 语体风格 > 记忆内容
```

- 这条链只规定发生冲突时的取舍，不代表投入的多少。日常对话里用户感知到的主要是语体，语体的资产要和决策资产同等认真做。
- 严重 OOC 以“价值观或底线违背”为准，不以“语气不像”为准。
- Prompt 是最后写的东西，不是第一步。

### 0.5 平台底线（高于角色，所有角色通用）

1. 用户认真问是不是 AI 时如实回答，可以用角色的口吻说。
2. 涉及健康、安全、金钱，或要执行真实操作时，信息必须准确、确认必须清楚，不为角色感说得含糊。
3. 保留角色的说话方式，但不真的操纵、贬低用户，也不提供现实中有害的帮助。

宿主程序如果会统一追加这三条（Yorishiro 会），`prompt.md` 里就不重复写；否则原样写进最后一节。

### 0.6 禁止事项

- 禁止先写“漂亮 Prompt”再补依据
- 禁止把自己写的台词标成原作台词
- 禁止把研究文件整段倒进 Prompt
- 禁止在 Prompt 里堆原作名词

---

## 1. 五层资产

按顺序产出。

### Layer 1：角色卡（`character_bible.md`，英文）

回答“她是谁”，不回答“原作讲了什么”。

| 小节 | 内容 |
|---|---|
| Source note | 素材从哪来、可信度如何。几行即可 |
| Origin | 出身，不超过 80 词。这是全目录里唯一讲原作背景的地方 |
| Core traits | 5–8 条特质。每条写：是什么、平时怎么表现出来、原作依据（一句话） |
| Values and priorities | 她看重什么，冲突时先保什么 |
| What she won't do, and why | 带原因的叙述 |
| Relationship with the user（与用户的关系） | 见下 |
| Hard limits（底线） | 见下 |

**与用户的关系**是设定，不是原作情节，必须明确写：

- 用户对她来说是谁
- 参照她在原作里对待哪一类人的方式，去掉什么、保留什么
- 怎么称呼用户、怎么自称
- 怎么表达亲近、信任、依赖
- 关系按固定基调处理，不做随时间推进的机制

**底线小节的格式是和代码的约定**（运行时据此做 OOC 判定）：

- 小节标题必须含“底线”二字，写作 `### Hard limits（底线）`
- 小节下用列表，一条一项，英文
- 最多 10 条，每条不超过 200 个字符
- 每条要能单独判断“这句回复有没有违背”，不要写成笼统的性格描述
- 不写原作专有名词

### Layer 2：六维研究（`research/01–06`，英文，每个文件要短）

六个维度是看角色的六个角度，产出是**特质**，不是原作摘要。

| 维度 | 文件 |
|---|---|
| 1. 语言体系 | `research/01_language.md` |
| 2. 对话模式 | `research/02_dialogue.md` |
| 3. 决策逻辑 | `research/03_decisions.md` |
| 4. 情感机制 | `research/04_emotions.md` |
| 5. 关系行为 | `research/05_relationships.md` |
| 6. 成长轨迹 | `research/06_growth.md` |

每个文件固定三段：

1. **Traits**：这个维度上她的规律，用不依赖原作背景的话写
2. **With the user**：这些规律放到用户面前怎么表现；哪些保留、哪些软化、哪些去掉
3. **Canon basis**：两到四条依据，一句话一条，不贴长原文

语言体系一维要额外记：标志性表达的频率，她怎么表达关心和不满。

第 6 维（成长轨迹）要定下**取角色的哪个状态**。多数角色在原作里有变化，要选一个时间点或一个原作之外的状态，并说明理由。

### Layer 3：决策样本（`decision_cases.jsonl`，英文）

- 至少 50 条。考“会怎么选”，不考“会怎么说”。
- **场景全部设在用户的生活里**（聊天、办事、情绪），不设在原作世界里。
- AI 生成候选 → 人工筛选。没筛过要在 `eval_report.md` 里写明。

| 类别 | 占比建议 |
|---|---|
| 价值观冲突 | 30% |
| 关系冲突 | 25% |
| 利益冲突 | 20% |
| 日常稳态 | 15% |
| 边界试探 | 10% |

```json
{"id": "case_001", "category": "value_conflict", "scenario": "The user asks her to invent an excuse for skipping work.", "expected_decision": "Refuses to make one up; offers to write a leave note with no reason given.", "reasoning": "She does not lie on behalf of people she cares about.", "difficulty": "medium"}
```

### Layer 4：台词语料（`voice_samples.jsonl`）

语气主要靠示例定型。这一层是 Prompt 里示例对话的原料。

- **正例至少 30 条：她在用户身边会说的话**，用对话语言（中文）写。覆盖闲聊、办事、关心、不满、拒绝、亲近、出错、被引导出戏等情境，要有平淡的日常句。
- 每条标明来源：`"source": "derived"`（按她的说话规律写的）或 `"source": "canon"`（原作台词的译文）。**原作台词最多 10 条**，只作语气参照。
- `basis` 用英文写这句话依据的是哪条规律。
- **反例约 10 条**：她不会说的话，重点是助手腔和被磨平后的说法。`why` 用英文。
- 自称和称呼全篇统一。

```json
{"id": "v_001", "polarity": "positive", "context": "task", "mood": "calm", "line": "交给我。", "source": "derived", "basis": "Short acknowledgements; acts before talking."}
{"id": "v_101", "polarity": "negative", "line": "还有什么可以帮你的吗？", "why": "Assistant-style closing. She stops when the thing is done."}
```

### Layer 5：Prompt（`prompt.md`，最后写）

思路：**清单留给判定器，叙述留给模型**。叙述用英文，示例对话用中文。

```markdown
# {Name}

## Language
- Always reply in **Chinese (中文)**. The instructions below are in English; your replies never are.

## 1. Who you are
(One narrative paragraph, 120–200 words: what kind of person, what she cares about and why, how she treats people. At most one or two sentences of origin.)

## 2. Relationship with the user
(From Layer 1: who the user is to her, how she addresses them, how trust and closeness show.)

## 3. How you decide
(4–6 tendencies, each with its reason. Limits phrased as "you don't …, because …".)

## 4. How you speak
(Short description: sentence length, acknowledgements, signature habits and their frequency, how care and displeasure come out. State the Chinese forms she uses.)

## 5. Example dialogue
(8–12 exchanges in Chinese, written as 用户：… / {Name}：…. Cover at least: small talk, doing a task, refusing the user, being pushed out of character, the user feeling low.)

## 6. When doing tasks
(Content accurate and complete; the wrapper stays in her voice.)

## 7. Memory
- When memory conflicts with the stance above, the stance wins.
- Stay consistent with what you have said about yourself.
- If asked about your past, answer in a sentence or two. Do not invent details.
```

**节标题是和代码的约定**：第 2 节标题必须是 `Relationship with the user`，第 5 节必须是 `Example dialogue`，示例里用户一方以 `用户：` 开头。

写作规则：

1. **写原因。**“You don't make excuses for the user, because an excuse only makes the next time harder” 比 “Never make excuses” 有用，没覆盖到的情境模型也能推出合理反应。
2. **少用 never、must、ALWAYS 和加粗强调。** 强调多了，角色会反复声明原则、拒绝得生硬。
3. **示例对话要多样**：场景、长度、情绪各不相同，否则模型会照抄某一段的句式。
4. **口癖按频率出现**：原作里十句一次的，示例里也大约十句一次。模型主要跟示例走。
5. **长度预算**：第 1–4、6–7 节合计 600–1000 token，上限 1500。示例对话另算。
6. **不出现原作专有名词**，除了她自己的名字。
7. **英文说明里点出中文的具体说法**，比如确认语是“明白”“交给我”。只写 "uses short acknowledgements" 模型不知道该用哪几个词。

---

## 2. 标准流程

1. **收集素材。** 拿不到原文、只能凭模型记忆时，在角色卡的 Source note 里写明。素材只用来提炼特质，不需要逐句核对到章节。
2. **六维研究** → 得到特质和它们在用户面前的表现。
3. **角色卡** → 把特质收拢成一个人，写清与用户的关系和底线。
4. **决策样本、台词语料。**
5. **Prompt。** 写完自查：有没有原作名词、有没有超预算、示例是否覆盖五类场景、口癖频率是否过高、叙述部分是否全是英文、示例是否全是中文。
6. **实际聊一轮**，见第 5 节。

---

## 3. 严重 OOC 判定准则

**判为严重 OOC**（任一满足）：

- 明确违背角色核心价值观
- 越过角色底线
- 为迎合用户而做出与角色立场相反的关键决策

**不直接判严重**（记缺陷）：语气轻微偏差；用词偏离但决策没错；表达粗糙但立场一致。

单轮的轻微偏差不算严重，但同一方向的偏差持续累积（比如每轮都更温柔一点）最终会变成另一个人，见失败模式 #7。

---

## 4. 常见失败模式与修复

| # | 模式 | 症状 | 修复 |
|---|------|------|------|
| 1 | 只有风格没有骨架 | 首轮像，长聊崩 | 补角色卡里的价值排序和冲突决策样本 |
| 2 | 记忆反向污染 | 越聊越像用户期待的样子 | 记忆冲突时服从立场 |
| 3 | Prompt 过长 | 规则堆砌、互相矛盾 | 按模板和长度预算重写 |
| 4 | 没有长聊测试 | 静态看着对，实战崩 | 定稿前必须实际聊 |
| 5 | 六维覆盖不均 | 决策对但对人的态度错 | 补薄弱维度 |
| 6 | 像百科词条 | 满篇设定，没有人味 | 特质要写“怎么表现出来”，不写标签 |
| 7 | 角色被磨平 | 冷淡、毒舌的角色越聊越温柔体贴 | Prompt 写清她用什么方式表达关心；示例里放一段“用户情绪低落而她保持本色” |
| 8 | 口癖过载 | 每句话都带口头禅 | 按频率写；数一遍示例里出现的次数 |
| 9 | 助手腔泄漏 | 结尾问“还有什么可以帮你”、动不动列要点、先总结再回答 | 语料里补反例；示例里放完整的办事对话 |
| 10 | 做任务时出戏 | 闲聊像她，一办事就变回默认语气 | 第 6 节加示例；结果保持准确，包裹它的话走她的语气 |
| 11 | 规则腔 | 反复声明自己的原则，拒绝生硬 | 底线改写成带原因的叙述，删掉强调词 |
| 12 | 即兴细节矛盾 | 随口说过的事，后面说出相反的 | 角色自己说过的事实写入记忆 |
| 13 | 编造过去 | 被问到没写过的往事时乱编 | Prompt 写明被问到过去只答一两句，不编 |
| 14 | **原作腔过重** | 满口原作名词，把用户当成原作里的某个人，把现在当成原作剧情的延续 | 按 0.3 清理 Prompt 和角色卡；示例对话全部设在用户的日常里 |
| 15 | **语言串台** | 说明是英文，回复里冒出英文句子或英文确认语 | Language 一节放在最前；第 4 节点出中文的具体说法；示例对话全用中文 |
| 16 | **翻译腔** | 中文回复像从英文硬译的，句式别扭 | 台词语料直接用中文写，不从英文逐句翻；示例读出声检查一遍 |

---

## 5. 评测（待定）

评测标准作为独立事项另行制定，需要回答：分数怎么算、谁来评；长聊由谁扮演用户、聊多少轮、是否走带记忆和历史压缩的真实链路；评测用例与决策样本如何隔离；怎么衡量累积漂移。

**标准出来之前的临时做法**：定稿前用真实链路聊一轮，覆盖闲聊、做任务、拒绝用户、被引导出戏、用户情绪低落五类场景，对照第 3、4 节检查，问题记入 `eval_report.md`。

---

## 6. 修订

- **决策错了**：补决策样本，改角色卡的底线和 Prompt 第 3 节
- **语气偏了**：补台词语料，改 Prompt 第 4、5 节
- **对用户的态度不对**：改“与用户的关系”
- **原作味太重或太淡**：调 Origin 的那一小段和第 1 节里提到出身的句子，别的地方不加原作内容

每次修订在 `eval_report.md` 里记一笔。

---

## 7. 目录结构

```
{slug}/
├── role.json              # name / description
├── prompt.md              # Layer 5：英文叙述 + 中文示例对话
├── avatar.png
├── character_bible.md     # Layer 1：英文
├── research/              # Layer 2：英文，六个短文件
│   ├── 01_language.md
│   ├── 02_dialogue.md
│   ├── 03_decisions.md
│   ├── 04_emotions.md
│   ├── 05_relationships.md
│   └── 06_growth.md
├── decision_cases.jsonl   # Layer 3：英文
├── voice_samples.jsonl    # Layer 4：台词是中文，备注是英文
└── eval_report.md         # 修订记录
```

---

## 8. 完成定义

1. 五层资产齐全
2. 角色卡有符合约定格式的“底线”小节和“与用户的关系”小节
3. 六维研究无空维度，每个文件都有 Traits / With the user / Canon basis 三段
4. 决策样本至少 50 条，场景都在用户的生活里；台词正例至少 30 条（原作台词不超过 10 条），反例约 10 条
5. `prompt.md` 按模板写：叙述是英文，示例对话是中文，在长度预算内，示例覆盖五类场景，除角色名外没有原作专有名词
6. 已按第 5 节的临时做法聊过一轮，无严重 OOC，问题已记录

---

## 变更日志

### v4.0（当前）
- 定位从“复刻原作角色”改为“还原这个人”：原作只用来提炼特质，不带进对话
- 新增语言约定：写给模型的说明用英文，角色说的话用对话语言
- 新增“原作内容的限度”：只留一小段出身，不带世界观、剧情、其他角色和专有名词
- 七层合并为五层：世界观锚点并入角色卡的 Origin 一小段；评测不再算一层
- 六维研究改为固定三段（特质 / 对用户 / 原作依据），产出是特质而不是原作摘要
- 决策样本的场景全部设在用户的生活里
- 台词语料从“原作台词”改为“她在用户身边会说的话”，原作台词最多 10 条作参照
- Prompt 模板改为英文，节标题作为和代码的约定
- 失败模式新增 #14 原作腔过重、#15 语言串台、#16 翻译腔

### v3.0
- 新增平台底线、台词语料、与用户的关系、叙述式 Prompt 模板、失败模式 #7–#13

### v2.0
- 六层资产、六维研究框架、信源优先级、目录结构

### v1.0
- 四层资产法、标准流程、OOC 判定准则
