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
                description: "Open a skill: written instructions for a particular kind of task. The skills are listed under \"Skills\".",
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The skill's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "plan",
            description: "Write or update your to-do list for a task that takes several steps. Call it before you start, and again each time a step is finished. \
                          Send the whole list every time. It is shown to the user and kept for you across messages. \
                          When the user gives the task up, or it was finished somewhere else, clear the list by sending empty steps.",
            parameters: json!({"type": "object", "properties": {"steps": {"type": "string", "description": "One step per line, each starting with [ ] if still to do or [x] if done. For example:\n[x] read the notes\n[ ] write the summary\nAn empty string clears the list."}}, "required": ["steps"]}),
            risk: Risk::Read,
            timeout: short,
        });
        out.push(Spec {
            name: "write_document",
            description: "Save a document you have written into the user's library (资料库) in the app: a note, a report, a web page, a script, any text file. \
                          Use it whenever the user asks you to write something they will want to keep or open, or asks you to save or put something in the library. \
                          The document exists only if you call this: saying it is saved without calling it saves nothing.",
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
                description: "Open a long-term memory file about the user (listed under \"Your long-term memory\").",
                parameters: json!({"type": "object", "properties": {"name": {"type": "string", "description": "The file's name as listed."}}, "required": ["name"]}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "memory_write",
                description: "Save something lasting about the user to long-term memory: who they are, people and pets in their life, preferences, plans, anything they ask you to remember. \
                              One topic per file; writing an existing name replaces it, so keep what still holds.",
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
                    description: "Look things up in your chronicle: the record of your earlier conversations with the user, one entry per stretch, kept after the chat has scrolled away. \
                                  Give a date and/or words to search, an id to open one entry, or nothing to list the latest titles.",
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
                    description: "Correct an entry in your chronicle when it is wrong, or when the user asks you to change it. Replaces the entry's content (and its title if you give one); its time stays.",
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
                    description: "Delete an entry from your chronicle, when the user asks you to forget it. The user is asked to confirm.",
                    parameters: json!({"type": "object", "properties": {"id": id}, "required": ["id"]}),
                    risk: Risk::Write,
                    timeout: short,
                },
            ]);
        }
        if !file_dirs(self.cfg).is_empty() {
            out.push(Spec {
                name: "list_dir",
                description: "List the files and folders in a directory on the user's computer. Only the allowed directories can be accessed.",
                parameters: path("Absolute path of the directory. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
            out.push(Spec {
                name: "read_file",
                description: "Read a text file on the user's computer. Only files inside the allowed directories can be read.",
                parameters: path("Absolute path of the file. `~` means the home directory."),
                risk: Risk::Read,
                timeout: short,
            });
            out.push(Spec {
                name: "write_file",
                description: "Create or overwrite a text file on the user's computer, inside the allowed directories. The user is asked to confirm first.",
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
            description: "Open a web page in the user's browser, or launch an application on their Mac. The user is asked to confirm first.",
            parameters: json!({"type": "object", "properties": {"target": {"type": "string", "description": "A URL starting with http:// or https://, or the name of an application such as Safari."}}, "required": ["target"]}),
            risk: Risk::Write,
            timeout: short,
        });
        out.extend([
            Spec {
                name: "schedule_add",
                description: "Set something for later: a reminder for the user, or something you should do or say then; you are prompted when it comes due. Only while the app is open; missed items fire when it opens.",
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
                description: "List what is currently scheduled for you, with the number of each item.",
                parameters: json!({"type": "object", "properties": {}}),
                risk: Risk::Read,
                timeout: short,
            },
            Spec {
                name: "schedule_cancel",
                description: "Cancel a scheduled item by its number (see schedule_list).",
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
                    description: "Read the user's calendar on this Mac: events between two dates, including repeating ones.",
                    parameters: json!({"type": "object", "properties": {
                        "from": {"type": "string", "description": "First day, YYYY-MM-DD."},
                        "to": {"type": "string", "description": "Last day, YYYY-MM-DD. Use the same day as `from` for a single day."}
                    }, "required": ["from", "to"]}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "calendar_add",
                    description: "Add an event to the user's calendar on this Mac. The user is asked to confirm first.",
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
                    description: "Read the user's open items in the Reminders app on this Mac.",
                    parameters: json!({"type": "object", "properties": {}}),
                    risk: Risk::Read,
                    timeout: slow,
                },
                Spec {
                    name: "todo_add",
                    description: "Add an item to the user's Reminders app on this Mac, which also reminds them on their phone. The user is asked to confirm first. For a reminder that you yourself should speak, use schedule_add instead.",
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
                    description: "List the user's Feishu (Lark) chats, most recently active first, or find chats by name. Gives each chat's id for feishu_messages.",
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "Optional. Part of a group chat's name. Leave out to list recent chats."}}}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_messages",
                    description: "Read the latest messages in one Feishu chat.",
                    parameters: json!({"type": "object", "properties": {"chat_id": {"type": "string", "description": "The chat's id, starting with oc_ (from feishu_chats)."}}, "required": ["chat_id"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
                Spec {
                    name: "feishu_search",
                    description: "Search the user's Feishu messages across all chats by keyword.",
                    parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "The keyword to search for."}}, "required": ["query"]}),
                    risk: Risk::Read,
                    timeout: short,
                },
            ]);
        }
        out.push(Spec {
            name: "delegate",
            description: "Hand a task to a helper that works on its own and reports back. Use it for anything that takes reading several web pages or files: looking something up, comparing sources, going through a folder. \
                          The helper cannot see this conversation and can only read, not change anything. For a single page or file you can read yourself, do not delegate.",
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
                description: "Run a shell command on the user's Mac and return its output. Commands that only read run directly (in a sandbox with no network that cannot write files), as long as every path is inside the home directory (not a dotfile or dot-directory, not ~/Library) or an allowed directory: ls, cat, head, tail, wc, grep, rg, find, stat, du, diff, git status/log/diff/show, chained with `cd <dir> &&`, `&&`, `;` and pipes into sort/uniq/cut/head/tail/wc/grep; quotes, globs and `2>/dev/null` are fine. Avoid `$`, backslashes and other redirection in them. Anything else the user sees and must confirm.",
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
                description: "Search the web. Returns a few results, each with a title, an address and an excerpt. Use it when you need current or factual information and do not already have the page's address; then read the most relevant result with fetch_url if the excerpt is not enough.",
                parameters: json!({"type": "object", "properties": {"query": {"type": "string", "description": "What to search for, as you would type it into a search engine. Use the language the answer is most likely written in."}}, "required": ["query"]}),
                risk: Risk::Read,
                timeout: short,
            });
        }
        out.push(Spec {
            name: "fetch_url",
            description: "Fetch a web page and return its text content. Use it when the user gives a link or asks about something on a specific page.",
            parameters: json!({"type": "object", "properties": {"url": {"type": "string", "description": "Full URL starting with http:// or https://"}}, "required": ["url"]}),
            risk: Risk::Read,
            timeout: short,
        });
        let w = image::prompt_words(self.cfg.image.active_model());
        out.push(Spec {
            name: "generate_image",
            description: "Draw a picture. The user sees your prompt first and may edit or cancel. Call it whenever they ask for a picture of anything, including you or the moment you share; saying it is drawn without calling it produces nothing. Drawn in the background; you are told when it is done.",
            parameters: json!({"type": "object", "properties": {
                "prompt": {"type": "string", "description": format!("What to draw, in English, about {}–{} words ({}–{} allowed). In this order: \
1) who or what, with the features that make them recognisable (face, hair, eyes, build, accessories); 2) pose, expression, action; 3) clothing, materials; \
4) setting; 5) light, time of day, colour; 6) shot size, angle, composition; 7) a concrete art style (medium, line, rendering). \
Visual detail only. With reference pictures, still name the character clearly at the start (if the task names them) and say how to use the reference pictures instead of repeating conflicting facial/body details.", w.recommended.0, w.recommended.1, w.min, w.max)},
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
