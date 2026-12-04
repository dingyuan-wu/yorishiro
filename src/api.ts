import { Channel, invoke } from "@tauri-apps/api/core";

export interface Role {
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
}

export interface Message {
  id: number;
  sender: "user" | "assistant";
  content: string;
  in_context: boolean;
  /** unix 秒 */
  created_at: number;
  tools: ToolRecord[];
}

export interface Config {
  base_url: string;
  model: string;
  api_key: string;
  history_budget: number;
  image: { url: string; command: string[]; autostart: boolean };
  /** 办事（调用工具）相关。model 为空表示办事也用对话的模型 */
  agent: { base_url: string; model: string; api_key: string; allowed_dirs: string[] };
}

/** 只写给出的键，其余不动 */
export interface ConfigPatch {
  base_url?: string;
  model?: string;
  api_key?: string;
  history_budget?: number;
  image_url?: string;
  image_autostart?: boolean;
  agent_base_url?: string;
  agent_model?: string;
  agent_api_key?: string;
  agent_allowed_dirs?: string[];
}

/** [相对路径, 内容] */
export type RoleFile = [string, string];

export type StreamEvent =
  | { type: "delta"; text: string }
  /** 工具调用的进度 */
  | { type: "tool"; name: string; status: "start" | "ok" | "error" | "cancelled" }
  /** 工具刚产出的图片，PNG 的 base64 */
  | { type: "image"; b64: string }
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
  generateImage: (prompt: string, size?: string, seed?: number) =>
    invoke<GeneratedImage[]>("generate_image", { req: { prompt, size, seed } }),

  getConfig: () => invoke<Config>("get_config"),
  saveConfig: (patch: ConfigPatch) => invoke<Config>("save_config", { patch }),
  /** 用还没保存的值测试；失败时 reject */
  testConnection: (baseUrl: string, model: string, apiKey: string) =>
    invoke<void>("test_connection", { baseUrl, model, apiKey }),
  openDataDir: () => invoke<void>("open_data_dir"),

  listRoles: () => invoke<Role[]>("list_roles"),
  /** files 里必须有 prompt.md */
  createRole: (slug: string, files: RoleFile[]) => invoke<void>("create_role", { slug, files }),
  /** 移到废纸篓；最后一个角色不能删 */
  deleteRole: (slug: string) => invoke<void>("delete_role", { slug }),
  roleFiles: (slug: string) => invoke<string[]>("role_files", { slug }),
  /** 原始字节：文本用 TextDecoder 解，图片包成 Blob */
  readRoleFile: (slug: string, path: string) => invoke<ArrayBuffer>("read_role_file", { slug, path }),
  saveRoleFiles: (slug: string, files: RoleFile[]) => invoke<void>("save_role_files", { slug, files }),

  /** 停止当前的生成。已收到的部分会存为一条回复；一个字都没有时 send 直接结束、不发 done */
  cancel: () => invoke<void>("cancel"),
  /** 读历史消息里工具产出的图片 */
  toolImage: (path: string) => invoke<ArrayBuffer>("tool_image", { path }),
  /** on=false：这条消息保留但不再发给模型（「不像她」） */
  setInContext: (id: number, on: boolean) => invoke<void>("set_in_context", { id, on }),
  history: (role: string) => invoke<Message[]>("history", { role }),
  /** 流式回复；出错时 reject，错误信息是字符串 */
  send(role: string, text: string, onEvent: (e: StreamEvent) => void) {
    const channel = new Channel<StreamEvent>();
    channel.onmessage = onEvent;
    return invoke<void>("send", { role, text, onEvent: channel });
  },
};
