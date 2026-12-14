import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

export interface Maintenance {
  role: string;
  kind: "memory" | "day" | "compact";
  stage: "waiting" | "generating" | "saving" | "done" | "paused" | "partial" | "failed";
  started: number;
  done: number;
  total: number;
  batch: number;
}

export interface Role {
  pokes?: string[];
  slug: string;
  name: string;
  description: string;
}

/** 一条回复在生成过程中调用过的一次工具 */
export interface ToolRecord {
  name: string;
  /** 模型给的参数，JSON 文本 */
  args: string;
  result: string;
  status: "ok" | "error" | "cancelled";
  /** 工具产出的图片的路径 */
  image: string | null;
  /** 执行前问过用户，用户点了确认 */
  confirmed: boolean;
}

/** 确认卡片：内容由程序从工具的真实参数生成 */
export interface Card {
  ref_groups: { label: string; count: number }[];
  tool: string;
  title: string;
  /** [标签, 内容] */
  lines: [string, string][];
  risk: "write" | "external";
  /** 能不能选「以后不再问」 */
  can_always: boolean;
  /** 第一行的内容可以改，改完随确认一起送回 */
  editable: boolean;
  /** 可选的规格 [WxH, 名字]；非空时让用户选一个，随确认一起送回 */
  sizes: [string, string][];
  /** 默认选中的规格 */
  size: string;
  /** 可选的清晰度（云端模型才有） */
  resolutions: string[];
  resolution: string;
}

/** 确认时随卡片送回的改动 */
export interface CardEdit {
  ref_group?: string;
  prompt?: string;
  /** 由卡片内「AI 补充」同步更新的中文说明 */
  prompt_zh?: string;
  size?: string;
  resolution?: string;
}

/** 画图确认卡片里「AI 补充」返回的结果 */
export interface RefinedPrompt {
  prompt: string;
  prompt_zh: string;
}

export type Decision = "approve" | "always" | "deny";

/** 回复之后的检查结果 */
export interface Judged {
  excluded: boolean;
  /** 哪条回复 */
  id: number;
  mood: "calm" | "pleased" | "annoyed";
}

export interface Message {
  id: number;
  sender: "user" | "assistant";
  content: string;
  in_context: boolean;
  /** 通道：role（角色对话）或 narrator（@旁白 通道，默认角色无感） */
  channel?: "role" | "narrator";
  /** unix 秒 */
  created_at: number;
  tools: ToolRecord[];
  /** 用户随这条消息发来的图片：本机路径；刚发出、还没重新读历史时是 data URL */
  images: string[];
  /** 这条回复的思考过程，没有就是空串 */
  thinking: string;
  /** 说这条回复的模型（配置里的名字），没记的为空 */
  model: string;
  /** 这条回复背后编排者派了哪几步活、给了谁、结果如何，没有就是空串 */
  steps: string;
}

/** 一个外部的工具服务（MCP）。url 和 command 二选一 */
export interface McpServer {
  name: string;
  url: string;
  /** 在本机启动的命令和参数 */
  command?: string[];
  /** HTTP 请求带的头，放密钥用 */
  headers?: Record<string, string>;
  /** 启动本机命令时加的环境变量 */
  env?: Record<string, string>;
  /** 只接这几个工具；界面上不改它，保存时原样带回去 */
  tools?: string[];
  /** 停用：配置留着，但不连接 */
  disabled?: boolean;
}

/** 一个可用的模型 */
export interface Model {
  /** 自己起的名字，配置里靠它引用，界面上显示它 */
  name: string;
  base_url: string;
  /** 服务端的模型名 */
  model: string;
  api_key: string;
  /** 原样并进请求体的额外参数，只能在 config.yaml 里改；界面上保存时原样带回去 */
  extra?: Record<string, unknown>;
  /** 这个模型的思考能不能开关。能的话对话里选中它时旁边多一个「思考」开关 */
  thinking?: boolean;
}

export interface Config {
  models: Model[];
  /** 默认的主模型，models 里的一个名字 */
  default_model: string;
  /** 后台的事（摘要、猜下一句、情绪、整理记忆、写她的一天）用的模型。为空跟随主模型 */
  background_model: string;
  orchestrator_model: string;
  /** 接进来的外部工具服务 */
  mcp?: McpServer[];
  history_budget: number;
  /** 一次发给模型的全部内容的上限 */
  context_limit: number;
  /** 回复之后检查底线和情绪 */
  judge: boolean;
  /** 回复之后猜用户下一句，显示在输入框里 */
  suggest: boolean;
  /** 隔一阵没说话时角色自己开口 */
  greet: boolean;
  greet_image: boolean;
  greet_hours: [number, number];
  greet_muted: string[];
  image: { url: string; command: string[]; autostart: boolean; model: string; local_model: string; size: string; resolution: string; api_key: string; api_url: string };
  /** 办事（调用工具）相关。model 是 models 里的一个名字，为空表示办事也用主模型 */
  agent: {
    model: string;
    allowed_dirs: string[];
    /** 完全放手的目录：在里面读写文件、执行命令都不再问 */
    trusted_dirs: string[];
    /** 选过「以后不再问」的工具 */
    auto_approve: string[];
    /** 是否开放执行命令的工具 */
    shell: boolean;
    calendar: boolean;
    search_url: string;
    search_key: string;
    feishu_cli: string;
  };
}

/** 只写给出的键，其余不动 */
export interface ConfigPatch {
  /** 整个模型列表，给了就整体替换 */
  models?: Model[];
  previous_models?: Model[];
  default_model?: string;
  background_model?: string;
  orchestrator_model?: string;
  history_budget?: number;
  context_limit?: number;
  judge?: boolean;
  suggest?: boolean;
  greet?: boolean;
  greet_image?: boolean;
  greet_hours?: [number, number];
  greet_muted?: string[];
  /** 整个外部工具服务的列表，给了就整体替换 */
  mcp?: McpServer[];
  image_url?: string;
  image_autostart?: boolean;
  image_model?: string;
  image_local_model?: string;
  image_size?: string;
  image_resolution?: string;
  image_api_key?: string;
  image_key_endpoint?: string;
  image_api_url?: string;
  agent_model?: string;
  agent_allowed_dirs?: string[];
  agent_trusted_dirs?: string[];
  revoke_approval?: string;
  agent_shell?: boolean;
  agent_calendar?: boolean;
  agent_search_url?: string;
  agent_search_key?: string;
  agent_feishu_cli?: string;
}

/** [相对路径, 内容] */
export type RoleFile = [string, string];

/** 后台任务的状态 */
export interface BackgroundJob {
  id: number;
  role: string;
  kind: "image" | "task";
  title: string;
  /** 点开后看的全部参数：画图是提示词、尺寸、参考图等，一行一项 */
  detail: string;
  state: "waiting" | "running" | "done" | "failed" | "cancelled";
  /** 画图回挂到的原消息 id */
  message_id?: number | null;
  /** 画图成功时的图片路径 */
  image?: string | null;
  /** 失败时的错误原因 */
  error?: string | null;
}

/** 下一次发给模型的上下文由哪几部分组成 */
export interface ContextUsage {
  /** [名字, 大小]，大小是估算的 token 数 */
  parts: [string, number][];
  /** 这一轮历史原文的上限：配置的预算，总量快到上限时会更小 */
  budget: number;
  /** 全部内容的上限 */
  limit: number;
  /** 手动压缩能压掉多少条 */
  compactable: number;
  /** 还在窗口里的消息数，和会发给模型的消息总数 */
  in_window: number;
  messages: number;
}

/** 设置的数据页第一层：数据目录里有什么、各占多少，和每个角色一张卡 */
export interface DataOverview {
  dir: string;
  /** [名字, 字节数, 文件数] */
  parts: [string, number, number][];
  messages: number;
  /** summarized：其中已经整理过的（进了摘要和完整记录） */
  roles: { slug: string; name: string; messages: number; summarized: number; memories: number; mood: string }[];
  skills: { name: string; description: string }[];
}

/** 完整记录里的一段。from、to 是 YYYY-MM-DD HH:MM */
export interface ChronicleEntry {
  id: string;
  title: string;
  from: string;
  to: string;
  content: string;
}

/** 数据页点进一个角色看到的 */
export interface RoleData {
  /** 带给模型的摘要 */
  summary: string;
  /** 整理过多少条消息 */
  summarized: number;
  /** 完整记录，新的在前 */
  chronicle: ChronicleEntry[];
  state: { mood: string; on_mind: string[]; dates: { date: string; what: string }[] };
  /** 最近写过的一天：[日期, 内容] */
  day: [string, string] | null;
  memories: { name: string; description: string; content: string; expires: string; expired: boolean; proposal?: string; queued: string[] }[];
}

/** 资料库里的一项：对话里画的图、写的文件、看过的网页 */
export interface LibraryItem {
  kind: "media" | "file" | "page";
  title: string;
  /** 图片和文件是本机路径，网页是网址 */
  target: string;
  /** unix 秒 */
  created_at: number;
  /** 出自哪条回复 */
  message_id: number;
}

/** 办事模型拒答或未调用任何工具而未能执行的任务，供前端暴露给用户并决策/重试 */
export interface FailedTask {
  task: string;
  who: string;
  reason: string;
  her: boolean;
  private: boolean;
  refs: number[];
  /** 在所属历史消息 steps 中的步骤序号（从 0 开始） */
  step_index?: number;
}

export type StreamEvent =
  | { type: "warning"; text: string }
  | { type: "delta"; text: string }
  /** 思考过程的一段 */
  | { type: "thinking"; text: string }
  /** 工具调用的进度 */
  | { type: "tool"; name: string; status: "start" | "ok" | "error" | "cancelled"; args: string | null }
  /** 工具刚产出的图片，PNG 的 base64 */
  | { type: "image"; b64: string }
  /** 有后果的操作在等用户确认，用 resolveConfirm 回应 */
  | { type: "confirm"; id: number; card: Card }
  /** 办事模型未执行工具（被拒答或答非所问），暴露给用户决策与重试 */
  | { type: "task_failed"; task: FailedTask }
  | { type: "done"; message: Message };

/** 本地生图服务状态。managed：由本应用拉起，只有这种能在应用里停止 */
export type ImageStatus =
  | { state: "stopped"; error: string | null }
  | { state: "starting" }
  | { state: "running"; model_loaded: boolean; managed: boolean };

export interface GeneratedImage {
  path: string;
  seed: number;
  /** PNG 的 base64 */
  b64: string;
}

export const api = {
  imageStatus: () => invoke<ImageStatus>("image_status"),
  imageStart: () => invoke<void>("image_start"),
  imageStop: () => invoke<void>("image_stop"),
  /** 一张约 20–30 秒；服务没在跑时会先自动拉起 */
  generateImage: (prompt: string, size?: string, seed?: number, idleRole?: string) =>
    invoke<GeneratedImage[]>("generate_image", { idleRole, req: { prompt, size, seed } }),

  getConfig: () => invoke<Config>("get_config"),
  /** 用户写的关于自己的档案，所有角色共用，每轮都发给模型 */
  localRules: () => invoke<string>("local_rules"),
  saveLocalRules: (previous: string, text: string) => invoke<void>("save_local_rules", { previous, text }),
  userProfile: () => invoke<string>("user_profile"),
  saveUserProfile: (text: string) => invoke<void>("save_user_profile", { text }),
  saveConfig: (patch: ConfigPatch) => invoke<Config>("save_config", { patch }),
  /** 用还没保存的值测试；失败时 reject */
  testConnection: (baseUrl: string, model: string, apiKey: string) =>
    invoke<void>("test_connection", { baseUrl, model, apiKey }),
  /** 在访达里打开数据目录，或它下面的一个子目录 */
  /** role 只对 memory 有用：直接打开这个角色的那一份 */
  openDataDir: (sub?: "memory" | "skills" | "images" | "roles", role?: string) => invoke<void>("open_data_dir", { sub, role }),
  dataOverview: () => invoke<DataOverview>("data_overview"),
  editMemory: (role: string, previous: RoleData["memories"][number], content: string | null, expires: string) =>
    invoke<void>("edit_memory", { role, previous, content, expires, delete: content === null }),
  roleData: (role: string) => invoke<RoleData>("role_data", { role }),
  chronicleSave: (role: string, id: string, title: string, content: string) => invoke<void>("chronicle_save", { role, id, title, content }),
  chronicleDelete: (role: string, id: string) => invoke<void>("chronicle_delete", { role, id }),
  /** 清空和这个角色的对话（消息、摘要、任务清单）；memory 为真时连她的长期记忆一起。返回删了几条消息 */
  resetRole: (role: string, memory: boolean) => invoke<number>("reset_role", { role, memory }),

  listRoles: () => invoke<Role[]>("list_roles"),
  /** 数据目录 skills/ 下的技能；对话里以 /名字 开头就是指定用它 */
  listSkills: () => invoke<{ name: string; description: string }[]>("list_skills"),
  /** files 里必须有 prompt.md */
  createRole: (slug: string, files: RoleFile[], restore: boolean) => invoke<void>("create_role", { slug, files, restore }),
  /** 移到废纸篓；最后一个角色不能删 */
  deleteRole: (slug: string) => invoke<void>("delete_role", { slug }),
  roleFiles: (slug: string) => invoke<string[]>("role_files", { slug }),
  /** 原始字节：文本用 TextDecoder 解，图片包成 Blob */
  readRoleFile: (slug: string, path: string) => invoke<ArrayBuffer>("read_role_file", { slug, path }),
  saveRoleFiles: (slug: string, files: RoleFile[]) => invoke<void>("save_role_files", { slug, files }),

  /** 停止当前的生成。已收到的部分会存为一条回复；一个字都没有时 send 直接结束、不发 done */
  /** 停止界面编号是 key 的那一轮，排在后端队里的也停 */
  cancelJob: (id: number) => invoke<void>("cancel_job", { id }),
  cancel: (key: string) => invoke<void>("cancel", { key }),
  /** 再开一个对话窗口，打开就是这个角色 */
  newWindow: (role: string) => invoke<void>("new_window", { role }),
  /** 订阅回复之后的检查结果；返回取消订阅的函数 */
  /** 猜的用户下一句。after 是它接在哪条回复后面 */
  onSuggested: (fn: (s: { role: string; after: number; text: string }) => void) => listen<{ role: string; after: number; text: string }>("suggested", (e) => fn(e.payload)),
  onJudged: (fn: (j: Judged) => void) => listen<Judged>("judged", (e) => fn(e.payload)),
  /** 把一张 PNG 存成角色的立绘 */
  setAvatar: (slug: string, file: string, png: Uint8Array) => invoke<void>("set_avatar", { slug, file, png: Array.from(png) }),
  resolveConfirm: (id: number, decision: Decision, edit?: CardEdit) => invoke<void>("resolve_confirm", { id, decision, edit }),
  library: (role: string) => invoke<LibraryItem[]>("library", { role }),
  /** 用系统默认的方式打开资料库里的文件或网页 */
  openChatLink: (target: string) => invoke<void>("open_chat_link", { target }),
  openLibraryItem: (role: string, target: string) => invoke<void>("open_library_item", { role, target }),
  /** 读历史消息里工具产出的图片 */
  toolImage: (path: string) => invoke<ArrayBuffer>("tool_image", { path }),
  /** on=false：这条消息保留但不再发给模型（「不像她」） */
  setInContext: (id: number, on: boolean) => invoke<void>("set_in_context", { id, on }),
  /** 手动压缩：把较早的对话并进摘要。返回压了多少条 */
  compact: (role: string) => invoke<number>("compact", { role }),
  /** 接进来的 MCP 服务的状态。refresh 为真时全部重新连一次 */
  mcpStatus: (refresh: boolean) => invoke<{ name: string; enabled: boolean; tools: string[]; error: string | null }[]>("mcp_status", { refresh }),
  /** 用还没保存的配置试连一个服务，返回它有哪些工具 */
  testMcp: (server: McpServer) => invoke<string[]>("test_mcp", { server }),
  /** 现在排着的定时任务，所有角色的 */
  schedules: () => invoke<{ id: number; role: string; at: number; repeat: string; text: string; claim?: string }[]>("schedules"),
  cancelSchedule: (id: number) => invoke<void>("cancel_schedule", { id }),
  /** 还没做完的任务清单，一行一步，以 [ ] 或 [x] 开头 */
  plan: (role: string) => invoke<string[]>("plan", { role }),
  /** 关掉任务清单 */
  clearPlan: (role: string) => invoke<void>("clear_plan", { role }),
  /** 后台任务开始、确认和结束 */
  recoveringImages: () => invoke<BackgroundJob[]>("recovering_images"),
  maintenance: (role: string) => invoke<Maintenance | null>("maintenance", { role }),
  onMaintenance: (fn: (state: Maintenance) => void) => listen<Maintenance>("maintenance", (e) => fn(e.payload)),
  onBackground: (fn: (job: BackgroundJob) => void) => listen<BackgroundJob>("background", (e) => fn(e.payload)),
  /** 后台任务（如画图）发来的确认卡片，不随这一轮结束清掉 */
  pendingCards: () => invoke<{ id: number; role: string; card: Card }[]>("pending_cards"),
  onConfirm: (fn: (c: { id: number; role: string; card: Card }) => void) => listen<{ id: number; role: string; card: Card }>("confirm", (e) => fn(e.payload)),
  /** 某张确认卡片已被回应或取消（多窗口与清空角色时同步收起） */
  onConfirmResolved: (fn: (id: number) => void) => listen<number>("confirm_resolved", (e) => fn(e.payload)),
  /** 后台任务做完后她主动说的话 */
  onSpoke: (fn: (role: string, message: Message) => void) => listen<{ role: string; message: Message }>("spoke", (e) => fn(e.payload.role, e.payload.message)),
  contextUsage: (role: string) => invoke<ContextUsage>("context_usage", { role }),
  history: (role: string, before?: number, query?: string, limit = 100) => invoke<Message[]>("history", { role, before, query, limit }),
  /** 每个角色的最后一条消息（内容截到 80 个字），会话列表用。没说过话的角色不在里面 */
  previews: () => invoke<{ role: string; sender: "user" | "assistant"; content: string; created_at: number }[]>("previews"),
  /** 流式回复；出错时 reject，错误信息是字符串。model 是这一轮用的主模型，不给就用默认的 */
  /** thinking：思考开关的状态。只对标了可以开关思考的模型传，别的模型不传。key 是这一轮的编号，停止时用 */
  regenerate(key: string, role: string, id: number, model: string | undefined, onEvent: (e: StreamEvent) => void) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<string | null>("regenerate", { key, role, id, model, onEvent: channel });
  },
  send(key: string, role: string, text: string, model: string | undefined, images: string[], thinking: boolean | undefined, onEvent: (e: StreamEvent) => void, chatOnly = false) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("send", { key, role, text, model, images, thinking, chatOnly, onEvent: channel });
  },
  /** `@旁白` 通道：直接指挥场外旁白，默认角色无感 */
  sendNarrator(key: string, role: string, text: string, model: string | undefined, images: string[], thinking: boolean | undefined, onEvent: (e: StreamEvent) => void) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("send_narrator", { key, role, text, model, images, thinking, onEvent: channel });
  },
  /** 「画这一段」：由旁白根据指定消息直接生成画图确认卡片并锚定回该消息 */
  drawMessage(key: string, role: string, messageId: number, model: string | undefined, onEvent: (e: StreamEvent) => void) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("draw_message", { key, role, messageId, model, onEvent: channel });
  },
  /** 画图确认卡片内按用户补充要求让模型改写英文提示词并同步中文说明 */
  refineImagePrompt(role: string, prompt: string, promptZh: string, instruction: string, model?: string) {
    return invoke<RefinedPrompt>("refine_image_prompt", { role, prompt, promptZh, instruction, model });
  },
  /** 重试一个失败/被拒的任务：支持改写任务说明与临时指定办事模型（不改 config.yaml），完成后自动更新原历史步骤状态 */
  retryTask(
    key: string,
    role: string,
    task: FailedTask,
    workerModel: string | undefined,
    mainModel: string | undefined,
    thinking: boolean | undefined,
    onEvent: (e: StreamEvent) => void,
    source?: { messageId?: number; stepIndex?: number; narrator?: boolean; anchorMessageId?: number },
  ) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("retry_task", {
      key,
      role,
      task,
      workerModel,
      mainModel,
      thinking,
      sourceMessageId: source?.messageId,
      sourceStepIndex: source?.stepIndex,
      narrator: source?.narrator,
      anchorMessageId: source?.anchorMessageId,
      onEvent: channel,
    });
  },
  /** 跳过办事模型，直接把提示词送入带确认卡片的后台画图流程，并回写原历史失败状态 */
  queueImageTask(
    role: string,
    prompt: string,
    opts: {
      promptZh?: string;
      size?: string;
      resolution?: string;
      withMe?: boolean;
      useAttached?: boolean;
      model?: string;
      sourceMessageId?: number;
      sourceStepIndex?: number;
      sourceToolIndex?: number;
    } = {},
  ) {
    return invoke<void>("queue_image_task", {
      role,
      prompt,
      promptZh: opts.promptZh,
      size: opts.size,
      resolution: opts.resolution,
      withMe: !!opts.withMe,
      useAttached: !!opts.useAttached,
      model: opts.model,
      sourceMessageId: opts.sourceMessageId,
      sourceStepIndex: opts.sourceStepIndex,
      sourceToolIndex: opts.sourceToolIndex,
    });
  },
  /** 把历史消息里的某个失败步骤标为已处理（如已忽略），返回更新后的 steps 文本 */
  resolveFailedStep(messageId: number, stepIndex: number, note: string) {
    return invoke<string | null>("resolve_failed_step", { messageId, stepIndex, note });
  },
};
