import { CSSProperties, useEffect, useMemo, useRef, useState } from "react";
import { api } from "./api";

export type Mood = "idle" | "listen" | "think" | "talk" | "poke" | "pleased";
export const MOODS: Record<Mood, string> = { idle: "平静", listen: "在听", think: "在想", talk: "说话中", poke: "不耐烦", pleased: "还行" };
const SPRITES = ["idle", "blink", "think", "poke", "pleased", "listen", "talk"] as const;
type Sprites = Partial<Record<(typeof SPRITES)[number], string>>;

interface Skin {
  /** 默认皮肤是空串，其余是 `skins/` 下的目录名 */
  id: string;
  name: string;
}

/**
 * 角色的立绘。`sprites/` 是默认皮肤，`skins/<目录名>/` 是其余的皮肤，里面的文件名相同：
 * 按状态命名的图，外加可选的 `skin.json`（`{ "name": 显示的名字, "background": 面板背景的 CSS }`）。
 * 选中的皮肤没有 `idle.png` 时用默认皮肤；默认皮肤也没有就拿 `avatar.png` 当平静那张；都没有时界面显示点阵脸。
 */
export function useSprites(slug: string | undefined, skin: string, refresh: unknown): { sprites: Sprites; skins: Skin[]; background?: string } {
  const empty = useMemo<{ sprites: Sprites; skins: Skin[]; background?: string }>(() => ({ sprites: {}, skins: [] }), []);
  const [state, setState] = useState<{ sprites: Sprites; skins: Skin[]; background?: string }>(empty);
  const held = useRef<string[]>([]);

  useEffect(
    () => () => {
      held.current.forEach((u) => URL.revokeObjectURL(u));
      held.current = [];
    },
    [],
  );

  useEffect(() => {
    if (!slug) {
      setState(empty);
      held.current.forEach((u) => URL.revokeObjectURL(u));
      held.current = [];
      return;
    }
    let live = true;
    const urls: string[] = [];
    (async () => {
      const files = await api.roleFiles(slug);
      const dirOf = (id: string) => (id ? `skins/${id}/` : "sprites/");
      const ids = ["", ...new Set(files.map((f) => /^skins\/([^/]+)\/idle\.png$/.exec(f)?.[1]).filter((id): id is string => !!id))].filter(
        (id) => files.includes(`${dirOf(id)}idle.png`),
      );
      const meta = async (id: string): Promise<{ name?: string; background?: string }> => {
        if (!files.includes(`${dirOf(id)}skin.json`)) return {};
        try {
          return JSON.parse(new TextDecoder().decode(await api.readRoleFile(slug, `${dirOf(id)}skin.json`)));
        } catch {
          return {};
        }
      };
      const metas = await Promise.all(ids.map(meta));
      const skins = ids.map((id, i) => ({ id, name: metas[i].name || id || "默认" }));
      const at = Math.max(0, ids.indexOf(skin));
      const dir = dirOf(ids[at] ?? "");
      const named = SPRITES.filter((n) => files.includes(`${dir}${n}.png`)).map((n) => [n, `${dir}${n}.png`] as const);
      const list = ids.length ? named : files.includes("avatar.png") ? [["idle", "avatar.png"] as const] : [];
      const loaded = await Promise.all(list.map(async ([name, path]) => [name, await api.readRoleFile(slug, path)] as const));
      if (!live) return;
      const sprites: Sprites = {};
      for (const [name, bytes] of loaded) {
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
        urls.push(url);
        sprites[name] = url;
      }
      const prev = held.current;
      held.current = urls;
      setState({ sprites, skins, background: metas[at]?.background });
      prev.forEach((u) => URL.revokeObjectURL(u));
    })().catch(() => {
      urls.forEach((u) => URL.revokeObjectURL(u));
      if (live) {
        const prev = held.current;
        held.current = [];
        setState(empty);
        prev.forEach((u) => URL.revokeObjectURL(u));
      }
    });
    return () => {
      live = false;
    };
  }, [slug, skin, refresh, empty]);
  return state;
}

/**
 * 静态图立绘：每个状态一张图叠在一起，只显示当前那张，换状态时淡入淡出。
 * 整张图的浮动、摇摆由 #stage 上的 data-mood 通过 CSS 决定。这个状态没有图时用平静那张。
 */
export function Sprite({ sprites, mood }: { sprites: Sprites; mood: Mood }) {
  const shown = sprites[mood] ? mood : "idle";
  const [blink, setBlink] = useState(false);
  // 眨眼：只在显示平静那张时，隔几秒把闭眼图叠上去一下
  useEffect(() => {
    if (shown !== "idle" || !sprites.blink) return;
    let timer = 0;
    const wait = () => {
      timer = window.setTimeout(
        () => {
          setBlink(true);
          timer = window.setTimeout(() => {
            setBlink(false);
            wait();
          }, 140);
        },
        2600 + Math.random() * 3400,
      );
    };
    wait();
    return () => {
      clearTimeout(timer);
      setBlink(false);
    };
  }, [shown, sprites.blink]);
  return (
    <div className="sprite">
      <div className="sprite-in">
        {(Object.keys(MOODS) as Mood[]).map(
          (m) => sprites[m] && <img key={m} src={sprites[m]} className={m === shown ? "on" : ""} alt="" draggable={false} />,
        )}
        {sprites.blink && <img src={sprites.blink} className={blink ? "blink on" : "blink"} alt="" draggable={false} />}
      </div>
    </div>
  );
}

/** 点阵脸。显示哪组眼睛和嘴由 #stage 上的 data-mood 通过 CSS 决定。 */
export function Face() {
  const dots = (pts: number[][]) => pts.map(([x, y]) => <circle key={`${x},${y}`} cx={x} cy={y} r="3.2" />);
  const bars = [61.8, 71.8, 81.8, 91.8, 101.8];
  return (
    <svg viewBox="0 0 170 170" aria-hidden="true" style={{ "--lit": "#F6F6F2" } as CSSProperties}>
      <defs>
        <pattern id="grid" width="10" height="10" patternUnits="userSpaceOnUse">
          <circle cx="5" cy="5" r="1.5" fill="#2B2B2B" />
        </pattern>
      </defs>
      <rect width="170" height="170" fill="url(#grid)" />
      <g className="gaze">
        <g className="eyes">
          <g className="x x-idle lit">
            <rect x="41.8" y="51.8" width="26.4" height="26.4" rx="3.2" />
            <rect x="101.8" y="51.8" width="26.4" height="26.4" rx="3.2" />
            <circle className="hot" cx="55" cy="65" r="3.2" />
            <circle className="hot" cx="115" cy="65" r="3.2" />
          </g>
          <g className="x x-think lit">
            {dots([
              [45, 65],
              [55, 65],
              [65, 65],
              [55, 55],
              [105, 65],
              [115, 65],
              [125, 65],
              [115, 55],
            ])}
          </g>
          <g className="x x-poke hot">
            {dots([
              [45, 45],
              [55, 55],
              [45, 65],
              [55, 65],
              [65, 65],
              [125, 45],
              [115, 55],
              [105, 65],
              [115, 65],
              [125, 65],
            ])}
          </g>
          <g className="x x-pleased lit">
            {dots([
              [45, 70],
              [55, 60],
              [65, 70],
              [105, 70],
              [115, 60],
              [125, 70],
            ])}
          </g>
        </g>
      </g>
      <g className="m m-idle lit">
        {dots([
          [75, 115],
          [85, 115],
          [95, 115],
        ])}
      </g>
      <g className="m m-listen lit">{dots([[85, 115]])}</g>
      <g className="m m-talk lit">
        {bars.map((x) => (
          <rect key={x} x={x} y="100" width="6.4" height="30" rx="3.2" />
        ))}
      </g>
      <g className="m m-think lit">
        {dots([
          [75, 115],
          [85, 115],
          [95, 115],
        ])}
      </g>
      <g className="m m-poke hot">
        {dots([
          [65, 115],
          [75, 115],
          [85, 115],
          [95, 115],
          [105, 115],
        ])}
      </g>
      <g className="m m-pleased lit">
        {dots([
          [65, 110],
          [75, 118],
          [85, 121],
          [95, 118],
          [105, 110],
        ])}
      </g>
    </svg>
  );
}
