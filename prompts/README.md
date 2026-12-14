# 提示词维护

想调整角色对话，先看 [character.md](character.md)。想改“还在等确认”时的说法，直接编辑 [examples.md](examples.md) 里的对话。用自然语言写即可，时间、角色名、记忆、工具清单和执行结果由应用补入。

| 想调整的行为 | 文件 |
|---|---|
| 角色说话与能力边界 | [角色](character.md)、[平台规则](platform.md)、[资料和语气样本](context.md) |
| 如何转述工具结果 | [执行说明](responses.md)、[回复示例](examples.md) |
| 何时使用工具、如何分工 | [编排](orchestrator.md)、[办事](worker.md)、[子代理](subagent.md)、[工具说明](tools.md) |
| 旁白 | [判断任务](narrator-routing.md)、[场外回复](narrator.md)、[仅写生图提示词](image-draft.md) |
| 画图 | [画这一段](drawing.md)、[改写画图提示词](refine-image.md)、[构图要求](tools.md#image-composition) |
| 记忆与日常 | [记忆整理](memory.md)、[每日生活](daily.md)、[主动问候和任务通知](proactive.md) |
| 回复检查和输入建议 | [对话分析](analysis.md) |
| 默认角色和新建角色 | [默认角色](roles/default.md)、[新角色](roles/new.md)、[设定集](roles/bible.md)、[研究模板](roles/research.md) |

## 怎么写示例

在 examples.md 对应状态下写一组简短问答。确认卡已发出时，只写用户下一步能做什么。后台运行中时，避免承诺完成时间。图片已经显示时，可以请用户查看。

普通角色回复和重试只参考最后一步中最后一次工具调用匹配的示例，最多一组。示例不进入工具记录、办事请求和旁白。角色自己的说话习惯仍从数据目录 roles 下对应角色的 voice_samples.jsonl 轮换选取正例。修改内置模板不会覆盖已有角色。

## 编辑和检查

- 整篇使用的文档可以自由调整标题。多场景文档按二级标题选取正文，包括 context、responses、examples、subagent、tools、memory、daily、proactive 和 analysis。保留这些二级标题，正文内可以添加三级标题。
- 保留 JSON 输出示例中的字段名。工具参数、权限、数据筛选和状态标记由 Rust 管理。提示词里没有模板变量，也无需转义 JSON 花括号。
- 运行 `python3 tests/prompts.py` 检查章节和占位符。完整回归使用 `make check`。Rust 和前端在构建时嵌入文件，修改后需要重新构建。

## 角色语气与底线

角色目录的 voice_samples.jsonl 每行一条。只读取 polarity 为 positive 的台词。context 使用 small_talk、care、repair、task、praise 或 love。普通场景最多选两句，明确的亲近表达最多选一句。近期六条角色回复中已出现的样本跳过。未标场景的旧样本可作通用候选，建议只保留适用于所有情境的语句。

角色底线写在 character_bible.md 标题含“底线”的列表中，最多十条。开启“情绪与角色底线”后，本机模型检查普通回复。若主模型在本机、后台模型在远端，带底线的检查和合并的输入建议改走本机。纯远端配置只判断情绪。明显违反底线的普通回复仍在聊天记录里，可点击消息下方的撤销恢复。工具执行记录保留。

用 `cargo run -p yorishiro-core --example voice_eval -- 2b gemma qwen` 比较两个已配置的本机模型。评测仅使用角色文件和虚构的连续对话。前六字重复次数和旁白轮数用来定位可能重复的片段，情绪衔接和事实准确性需要阅读回复判断。
