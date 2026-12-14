import { memo, useCallback, useEffect, useRef, useState } from "react";
import { api, Config, ConfigPatch, Role } from "./api";
import { Switch, Row } from "./SettingFields";
import RoleEditor from "./RoleEditor";
import { ModelPane } from "./ModelPane";
import { ImagePane } from "./ImagePane";
import { DataPane, MePane } from "./DataPane";
import { McpPane } from "./McpPane";

/** 只影响界面的偏好，存在 localStorage，不进 config.yaml */
export interface Prefs {
  portrait: boolean;
  gaze: boolean;
  poke: boolean;
  /** 对话里的图片只显示占位条，点开才看 */
  foldImages?: boolean;
  accent: string;
}

interface Props {
  open: boolean;
  onClose: () => void;
  prefs: Prefs;
  setPrefs: (p: Prefs) => void;
  roles: Role[];
  slug?: string;
  busy: boolean;
  /** 正在回复中的角色，用于精确禁用对应角色的清空/重置按钮 */
  replying?: string;
  onSwitch: (slug: string) => void;
  /** 当前角色的对话被清空了 */
  onReset: () => void;
  reloadRoles: () => Promise<void>;
  toast: (text: string) => void;
}

const PANES = [
  ["model", "模型"],
  ["role", "角色"],
  ["me", "关于你"],
  ["look", "立绘与外观"],
  ["image", "生图服务"],
  ["mcp", "外部工具"],
  ["keys", "快捷键"],
  ["data", "数据"],
] as const;
type Pane = (typeof PANES)[number][0];

const ACCENTS = [
  ["#E3241B", "红"],
  ["#1F3FE0", "蓝"],
  ["#0A7D4B", "绿"],
  ["#B5179E", "品红"],
];
const Keys = ({ keys }: { keys: string[] }) => (
  <span className="keys">{keys.map((k) => <span className="key" key={k}>{k}</span>)}</span>
);

const Settings = memo(function Settings({ open, onClose, prefs, setPrefs, toast, onReset, replying, ...roleProps }: Props) {
  const [pane, setPane] = useState<Pane>("model");
  const [cfg, setCfg] = useState<Config>();
  const fail = useCallback((e: unknown) => toast(String(e)), [toast]);

  // 每次打开都重读：配置文件可能在外面被改过。焦点移进设置里，不然还停在下面的输入框，接着打字回车就发出去了
  const dialog = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    let active = true;
    api.getConfig().then((c) => active && setCfg(c)).catch((e) => active && fail(e));
    dialog.current?.focus();
    return () => {
      active = false;
    };
  }, [open, fail]);

  /** 保存成功返回 true；失败时提示原因并返回 false，调用方据此决定要不要收起表单 */
  const save = (patch: ConfigPatch) =>
    api.saveConfig(patch.models ? { ...patch, previous_models: cfg?.models } : patch).then(
      (c) => {
        setCfg(c);
        toast("已保存");
        return true;
      },
      (e) => {
        fail(e);
        return false;
      },
    );

  // 一直挂着、只是藏起来：关掉设置再打开，角色编辑器里没保存的内容还在
  return (
    <div id="settings" hidden={!open}>
      <div className="scrim" onClick={onClose} />
      <div className="win panel" role="dialog" aria-modal="true" aria-label="设置" tabIndex={-1} ref={dialog}>
        <nav className="snav" aria-label="设置分类">
          <h2>SET<br />TINGS</h2>
          {PANES.map(([key, label], i) => (
            <button key={key} aria-pressed={pane === key} onClick={() => setPane(key)}>
              <span>0{i + 1}</span>{label}
            </button>
          ))}
          <div className="ver mono">YORISHIRO v0.1.0</div>
        </nav>
        <div className="sbody scroll">
          <button className="btn sclose" onClick={onClose} aria-label="关闭设置">关闭　esc</button>

          {pane === "model" && cfg && <ModelPane cfg={cfg} save={save} slug={roleProps.slug} />}

          <section className="pane rolepane" hidden={pane !== "role"}>
            <RoleEditor toast={toast} {...roleProps} />
          </section>

          {pane === "look" && (
            <section className="pane">
              <header><h2 className="h">LOOK</h2><p>立绘怎么出现，界面用什么颜色。</p></header>
              <Row title="显示立绘" note="也可以在对话窗口右上角切换，或按 ⌘\">
                <Switch on={prefs.portrait} label="显示立绘" onChange={(portrait) => setPrefs({ ...prefs, portrait })} />
              </Row>
              <Row title="视线跟随" note="眼睛跟着鼠标走">
                <Switch on={prefs.gaze} label="视线跟随" onChange={(gaze) => setPrefs({ ...prefs, gaze })} />
              </Row>
              <Row title="被戳时有反应" note="点一下立绘，会换个表情">
                <Switch on={prefs.poke} label="被戳时有反应" onChange={(poke) => setPrefs({ ...prefs, poke })} />
              </Row>
              <Row title="折叠对话里的图片" note="打开后图片默认折叠。对话里每张图都能单独点开、收起">
                <Switch on={!!prefs.foldImages} label="折叠对话里的图片" onChange={(foldImages) => setPrefs({ ...prefs, foldImages })} />
              </Row>
              <Row title="强调色" note="只用在主按钮、指示灯和眼睛上">
                <div style={{ display: "flex", gap: 8 }}>
                  {ACCENTS.map(([color, name]) => (
                    <button
                      key={color}
                      className="swatch"
                      aria-pressed={prefs.accent === color}
                      aria-label={name}
                      style={{ background: color }}
                      onClick={() => setPrefs({ ...prefs, accent: color })}
                    />
                  ))}
                </div>
              </Row>
            </section>
          )}

          {pane === "image" && cfg && <ImagePane cfg={cfg} save={save} active={open} />}

          {pane === "mcp" && cfg && <McpPane cfg={cfg} save={save} fail={fail} active={open} />}

          {pane === "keys" && (
            <section className="pane">
              <header><h2 className="h">KEYS</h2><p>在应用窗口里生效。</p></header>
              <Row title="显示 / 隐藏立绘"><Keys keys={["⌘", "\\"]} /></Row>
              <Row title="切换角色" note="换到下一个角色"><Keys keys={["⌘", "K"]} /></Row>
              <Row title="打开 / 关闭设置"><Keys keys={["⌘", ","]} /></Row>
              <Row title="搜索当前角色聊天记录"><Keys keys={["⌘", "F"]} /></Row>
              <Row title="打开 / 关闭资料库"><Keys keys={["⌘", "L"]} /></Row>
              <Row title="新窗口"><Keys keys={["⌘", "N"]} /></Row>
              <Row title="关闭大图、搜索或设置"><Keys keys={["Esc"]} /></Row>
              <Row title="采用建议"><Keys keys={["Tab"]} /></Row>
              <Row title="回看发过的内容"><Keys keys={["↑", "↓"]} /></Row>
              <Row title="切换到场外指令"><Keys keys={["@旁白"]} /></Row>
              <Row title="保存角色文件" note="在角色编辑器里"><Keys keys={["⌘", "S"]} /></Row>
            </section>
          )}

          {pane === "me" && <MePane fail={fail} toast={toast} active={open} />}

          {pane === "data" && <DataPane fail={fail} current={roleProps.slug} replying={replying} onReset={onReset} toast={toast} active={open} />}
        </div>
      </div>
    </div>
  );
});

export default Settings;
