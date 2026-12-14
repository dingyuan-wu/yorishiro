//! 工具清单：每个工具给模型看的名字、说明、参数，和它的风险等级、超时。

use super::*;

impl<A: Approver> Tools<'_, A> {
    /// 当前可用的工具。没配允许访问的目录就没有文件工具。
    pub fn specs(&self) -> Vec<Spec> {
        let short = Duration::from_secs(30);
        let path = |what: &str| json!({"type": "object", "properties": {"path": {"type": "string", "description": what}}, "required": ["path"]});
        let mut out = vec![];
        if !crate::skill::list(self.home).is_empty() {
            out.push(Spec {
                name: "skill",
                description: prompt!("tools", "skill"),
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The skill's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "plan",
            description: prompt!("tools", "plan"),
            parameters: json!({"type": "object", "properties": {"steps": {"type": "string", "description": "One step per line, each starting with [ ] if still to do or [x] if done. For example:\n[x] read the notes\n[ ] write the summary\nAn empty string clears the list."}}, "required": ["steps"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.push(Spec {
            name: "write_document",
            description: prompt!("tools", "write_document"),
            parameters: json!({"type": "object", "properties": {
                "name": {"type": "string", "description": "File name with extension, for example riemann.html or 周报.md."},
                "content": {"type": "string", "description": "The whole document."}
            }, "required": ["name", "content"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.extend([
            Spec {
                name: "memory_read",
                description: prompt!("tools", "memory_read"),
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The file's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "memory_write",
                description: prompt!("tools", "memory_write"),
                parameters: json!({"type": "object", "properties": {
                    "name": {"type": "string", "description": "Topic: lowercase letters, digits, hyphens, e.g. pets."},
                    "description": {"type": "string", "description": "One line in English for your memory list."},
                    "content": {"type": "string", "description": "The facts, short plain sentences in the user's language."}
                }, "required": ["name", "description", "content"]}),
                risk: Risk::Read,
                timeout: short,
            },
        ]);
        // 完整记录：有了才给。查是核心工具，改和删放在按需加载的组里
        if crate::chronicle::any(&crate::chronicle::dir(self.home, self.role)) {
            let id = json!({"type": "string", "description": "The entry's id as chronicle_read shows it, for example 2026-12-10-01."});
            out.extend([
                Spec {
                    name: "chronicle_read",
                    description: prompt!("tools", "chronicle_read"),
                    parameters: json!({"type": "object", "properties": {
                        "query": {"type": "string", "description": "Words to look for (any of them)."},
                        "date": {"type": "string", "description": "A day (YYYY-MM-DD) or a month (YYYY-MM)."},
                        "id": id
                    }}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "chronicle_write",
                    description: prompt!("tools", "chronicle_write"),
                    parameters: json!({"type": "object", "properties": {
                        "id": id,
                        "title": {"type": "string", "description": "A new title, or leave it out to keep the old one."},
                        "content": {"type": "string", "description": "The whole corrected entry, in the same style: neutral third person, in Chinese."}
                    }, "required": ["id", "content"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "chronicle_delete",
                    description: prompt!("tools", "chronicle_delete"),
                    parameters: json!({"type": "object", "properties": {"id": id}, "required": ["id"]}),
                    risk: Risk::Write,
                    timeout: short,
                },
            ]);
        }
        if !file_dirs(self.cfg).is_empty() {
            out.push(Spec {
                name: "list_dir",
                description: prompt!("tools", "list_dir"),
                parameters: path("Absolute path of the directory. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
            out.push(Spec {
                name: "read_file",
                description: prompt!("tools", "read_file"),
                parameters: path("Absolute path of the file. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
            out.push(Spec {
                name: "write_file",
                description: prompt!("tools", "write_file"),
                parameters: json!({"type": "object", "properties": {
                    "path": {"type": "string", "description": "Absolute path of the file. `~` means the home directory. Its folder must already exist."},
                    "content": {"type": "string", "description": "The full text to put in the file."}
                }, "required": ["path", "content"]}),
                risk: Risk::Write,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "open",
            description: prompt!("tools", "open"),
            parameters: json!({"type": "object", "properties": {"target": {"type": "string", "description": "A URL starting with http:// or https://, or the name of an application such as Safari."}}, "required": ["target"]}),
            risk: Risk::Write,
            timeout: short,
        });
        out.extend([
            Spec {
                name: "schedule_add",
                description: prompt!("tools", "schedule_add"),
                parameters: json!({"type": "object", "properties": {
                    "when": {"type": "string", "description": "Local time YYYY-MM-DD HH:MM, worked out from the current time."},
                    "text": {"type": "string", "description": "What to remind or do, clear on its own later."},
                    "repeat": {"type": "string", "description": "Optional: hourly, daily or weekly."}
                }, "required": ["when", "text"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "schedule_list",
                description: prompt!("tools", "schedule_list"),
                parameters: json!({"type": "object", "properties": {}}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "schedule_cancel",
                description: prompt!("tools", "schedule_cancel"),
                parameters: json!({"type": "object", "properties": {"id": {"type": "integer", "description": "The item's number."}}, "required": ["id"]}),
                risk: Risk::Read,
                timeout: short,
            },
        ]);
        if self.cfg.agent.calendar {
            // 第一次用要编译帮手、等用户点系统的授权框，所以放宽
            let slow = Duration::from_secs(150);
            out.extend([
                Spec {
                    name: "calendar_events",
                    description: prompt!("tools", "calendar_events"),
                    parameters: json!({"type": "object", "properties": {
                        "from": {"type": "string", "description": "First day, YYYY-MM-DD."},
                        "to": {"type": "string", "description": "Last day, YYYY-MM-DD. Use the same day as `from` for a single day."}
                    }, "required": ["from", "to"]}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "calendar_add",
                    description: prompt!("tools", "calendar_add"),
                    parameters: json!({"type": "object", "properties": {
                        "title": {"type": "string", "description": "The event's title."},
                        "start": {"type": "string", "description": "Local start time, YYYY-MM-DD HH:MM."},
                        "end": {"type": "string", "description": "Local end time, YYYY-MM-DD HH:MM."}
                    }, "required": ["title", "start", "end"]}),
                    risk: Risk::Write,
                    timeout: slow,
                },
                Spec {
                    name: "todo_list",
                    description: prompt!("tools", "todo_list"),
                    parameters: json!({"type": "object", "properties": {}}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "todo_add",
                    description: prompt!("tools", "todo_add"),
                    parameters: json!({"type": "object", "properties": {
                        "title": {"type": "string", "description": "What to be reminded of."},
                        "due": {"type": "string", "description": "Optional. Local time it is due, YYYY-MM-DD HH:MM."}
                    }, "required": ["title"]}),
                    risk: Risk::Write,
                    timeout: slow,
                },
            ]);
        }
        if !self.cfg.agent.feishu_cli.is_empty() {
            out.extend([
                Spec {
                    name: "feishu_chats",
                    description: prompt!("tools", "feishu_chats"),
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "Optional. Part of a group chat's name. Leave out to list recent chats."}}}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_messages",
                    description: prompt!("tools", "feishu_messages"),
                    parameters: json!({"type": "object", "properties": {"chat_id": {"type": "string", "description": "The chat's id, starting with oc_ (from feishu_chats)."}}, "required": ["chat_id"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_search",
                    description: prompt!("tools", "feishu_search"),
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "The keyword to search for."}}, "required": ["query"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
            ]);
        }
        out.push(Spec {
            name: "delegate",
            description: prompt!("tools", "delegate"),
            parameters: json!({"type": "object", "properties": {
                "task": {"type": "string", "description": "The task, complete enough to be understood on its own: what to find out or work out, with every name, address and path the helper needs."},
                "background": {"type": "boolean", "description": "true (the default): the helper works in the background, you answer the user now and are told the result later. false: wait for the report and use it in this same reply; only for quick tasks."}
            }, "required": ["task"]}),
            risk: Risk::Read,
            timeout: Duration::from_secs(600),
        });
        if self.cfg.agent.shell {
            out.push(Spec {
                name: "run_shell",
                description: prompt!("tools", "run_shell"),
                parameters: json!({"type": "object", "properties": {
                    "command": {"type": "string", "description": "The command line to run with zsh, from the home directory."},
                    "outside_sandbox": {"type": "boolean", "description": "Only for commands starting with `cd <trusted folder> &&`: those run without asking, in a sandbox with no network that can write only inside the trusted folders. Set true when the command needs the network or must write elsewhere; the user is asked first."}
                }, "required": ["command"]}),
                risk: Risk::External,
                timeout: Duration::from_secs(60),
            });
        }
        if !self.cfg.agent.search_url.is_empty() {
            out.push(Spec {
                name: "web_search",
                description: prompt!("tools", "web_search"),
                parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "What to search for, as you would type it into a search engine. Use the language the answer is most likely written in."}}, "required": ["query"]}),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "fetch_url",
            description: prompt!("tools", "fetch_url"),
            parameters: json!({"type": "object", "properties": {"url": {"type": "string", "description": "Full URL starting with http:// or https://"}}, "required": ["url"]}),
            risk: Risk::Read,
            timeout: short,
        });
        let w = image::prompt_words(self.cfg.image.active_model());
        out.push(Spec {
            name: "generate_image",
            description: prompt!("tools", "generate_image"),
            parameters: json!({"type": "object", "properties": {
                "prompt": {"type": "string", "description": format!("{} Aim for {}–{} words ({}–{} allowed).", prompt!("tools", "Image composition"), w.recommended.0, w.recommended.1, w.min, w.max)},
                "prompt_zh": {"type": "string", "description": "The same prompt in Chinese, sentence for sentence."},
                "use_attached": {"type": "boolean", "description": "true when the user sent a picture in this conversation and wants it used (drawn after, changed, or shown differently). It becomes the only reference."},
                "with_me": {"type": "boolean", "description": "true when you appear in the picture; your own reference pictures are then used."}
            }, "required": ["prompt", "prompt_zh"]}),
            // 每次都把提示词给用户看，可以改
            risk: Risk::External,
            // 首次要加载模型，单独放宽
            timeout: Duration::from_secs(600),
        });
        out
    }
}
