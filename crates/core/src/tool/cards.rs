//! 确认卡片：有后果的工具执行前，按真实参数生成给用户看的那张卡。

use super::*;

impl<A: Approver> Tools<'_, A> {
    /// 从工具的真实参数生成确认卡片。
    pub(super) fn card(&self, name: &str, args: &Value, risk: Risk) -> Result<Card, String> {
        let s = |k: &str| args[k].as_str().unwrap_or_default().to_string();
        let line = |label: &str, value: String| (label.to_string(), value);
        let mut ref_groups = vec![];
        let (title, lines) = match name {
            "write_file" => {
                let (path, content) = (resolve_new(self.cfg, &s("path"))?, s("content"));
                let mut lines = vec![line("路径", path.display().to_string()), line("长度", format!("{} 字", content.chars().count()))];
                if path.exists() {
                    lines.push(line("注意", "会覆盖已有的文件".into()));
                }
                lines.push(line("开头", content.chars().take(200).collect()));
                ("写入文件", lines)
            }
            "open" => {
                let t = s("target");
                ("打开", vec![line(if is_url(t.trim()) { "网址" } else { "应用" }, open_target(&t)?)])
            }
            "generate_image" => {
                // 字数不对就让模型重写，不拿去打扰用户
                let words = s("prompt").split_whitespace().count();
                let w = image::prompt_words(self.cfg.image.active_model());
                if !(w.min..=w.max).contains(&words) {
                    return Err(format!(
                        "the prompt has {words} words; rewrite it in English with about {}–{} words ({} at least, {} at most), and prompt_zh to match.",
                        w.recommended.0, w.recommended.1, w.min, w.max
                    ));
                }
                if s("prompt_zh").trim().is_empty() {
                    return Err("prompt_zh is empty: give the same prompt in Chinese.".into());
                }
                let mut lines = vec![line("提示词", s("prompt")), line("中文", s("prompt_zh"))];
                let sent = self.sent_refs(args).len().min(4);
                if args["use_attached"].as_bool().unwrap_or(false) || args["with_me"].as_bool().unwrap_or(false) {
                    let mut said = vec![];
                    if args["use_attached"].as_bool().unwrap_or(false) {
                        said.push(if sent == 0 { "对话里没有找到你发的图".into() } else { format!("你发的 {sent} 张") });
                    }
                    // 用户给了图就只用用户的，角色自己的不带
                    if args["with_me"].as_bool().unwrap_or(false) && sent == 0 {
                        ref_groups = crate::role::ref_groups(self.home, self.role, &format!("{} {}", s("prompt"), s("prompt_zh")));
                        let own = ref_groups[0].count;
                        said.push(if own == 0 { "这个角色还没有放参考图".into() } else { format!("她的 {own} 张") });
                    }
                    if !image::takes_refs(self.cfg.image.active_model()) {
                        ref_groups.truncate(1);
                        said.push(format!("当前模型 {} 用不了参考图，会被忽略", self.cfg.image.active_model()));
                    }
                    lines.push(line("参考图", said.join("；")));
                }
                lines.push(self.cfg.image.destination_line());
                ("画图", lines)
            }
            "run_shell" => ("执行命令", vec![line("命令", s("command")), line("工作目录", dirs::home_dir().unwrap_or_default().display().to_string())]),
            "fetch_url" => ("访问网页", vec![line("网址", s("url")), line("为什么问", "这一轮里已经读过本机的文件，联网前需要你确认".into())]),
            "calendar_add" => ("加到日历", vec![line("标题", s("title")), line("开始", s("start")), line("结束", s("end"))]),
            "todo_add" => ("加到提醒事项", vec![line("内容", s("title")), line("到期", if s("due").is_empty() { "没有设".into() } else { s("due") })]),
            "web_search" => ("联网搜索", vec![line("搜索词", s("query")), line("为什么问", "这一轮里已经读过本机的文件，联网前需要你确认".into())]),
            "delegate" => {
                ("交给帮手去查", vec![line("任务", s("task")), line("为什么问", "这一轮里已经读过本机的数据，帮手会联网，任务里可能带着这些内容".into())])
            }
            "memory_write" => (
                "写进记忆",
                vec![
                    line("名字", s("name")),
                    line("说明", s("description")),
                    line("内容", s("content")),
                    line("为什么问", "这一轮里读过网页或外部服务，记忆以后每轮都会带上".into()),
                ],
            ),
            "chronicle_write" => (
                "改完整记录",
                vec![
                    line("哪一段", s("id")),
                    line("标题", if s("title").trim().is_empty() { "不变".into() } else { s("title") }),
                    line("内容", s("content")),
                    line("为什么问", "这一轮里读过网页或外部服务，记录以后她会拿来回忆".into()),
                ],
            ),
            "chronicle_delete" => {
                let id = s("id");
                let e = crate::chronicle::list(&crate::chronicle::dir(self.home, self.role))
                    .into_iter()
                    .find(|e| e.id == id)
                    .ok_or_else(|| format!("there is no chronicle entry `{id}`."))?;
                (
                    "删掉一段完整记录",
                    vec![line("哪一段", format!("{} {}（{} – {}）", e.id, e.title, e.from, e.to)), line("内容", e.content.chars().take(200).collect())],
                )
            }
            "schedule_add" => (
                "定时任务",
                vec![
                    line("时间", s("when")),
                    line("重复", if s("repeat").is_empty() { "不重复".into() } else { s("repeat") }),
                    line("要做的事", s("text")),
                    line("为什么问", "这一轮里读过本机数据或网页，到点后她会自己去做这件事".into()),
                ],
            ),
            "schedule_cancel" => (
                "取消定时任务",
                vec![
                    line("编号", format!("#{}", args["id"].as_u64().unwrap_or(0))),
                    line("为什么问", "这一轮里读过本机数据或网页，改动定时任务前需要你确认".into()),
                ],
            ),
            "plan" => (
                "更新任务清单",
                vec![
                    line("清单", if s("steps").trim().is_empty() { "清空清单".into() } else { s("steps").chars().take(300).collect() }),
                    line("为什么问", "这一轮里读过本机数据或网页，任务清单以后每轮都会带上".into()),
                ],
            ),
            _ => (name, vec![line("参数", args.to_string())]),
        };
        let image = name == "generate_image";
        Ok(Card {
            tool: name.into(),
            title: title.into(),
            lines,
            risk,
            can_always: risk == Risk::Write && !image,
            editable: image,
            ref_groups,
            sizes: if image { image::SIZES.iter().map(|(v, _, n)| (v.to_string(), n.to_string())).collect() } else { vec![] },
            size: if image { self.cfg.image.size.clone() } else { String::new() },
            resolutions: if image && image::is_api(&self.cfg.image.model) { image::RESOLUTIONS.map(String::from).to_vec() } else { vec![] },
            resolution: if image { self.cfg.image.resolution.clone() } else { String::new() },
        })
    }
}
