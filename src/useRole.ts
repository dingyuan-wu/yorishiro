import { useCallback, useEffect, useRef, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { api, Role } from "./api";
import { useAvatars } from "./avatars";
import { useSprites } from "./Portrait";

type Preview = Awaited<ReturnType<typeof api.previews>>[number];

export function useRole() {
  const [roles, setRoles] = useState<Role[]>([]);
  // 新开的窗口由地址指定角色；否则回到上次退出前在聊的那个
  const isChildWindow = useRef(!!new URLSearchParams(location.search).get("role"));
  const [slug, setSlug] = useState(() => new URLSearchParams(location.search).get("role") ?? localStorage.getItem("yori.role") ?? undefined);
  useEffect(() => {
    if (slug && !isChildWindow.current) localStorage.setItem("yori.role", slug);
  }, [slug]);
  /** 回复完了、但当时没在看的角色，侧栏上标个点 */
  const [unread, setUnread] = useState<string[]>([]);
  const [error, setError] = useState<string>();
  const [settings, setSettings] = useState(false);
  /** 角色资源版本号：只在关闭设置或重载角色列表时递增，避免打开设置时重复重载立绘与头像 */
  const [roleAssetVersion, setRoleAssetVersion] = useState(0);
  const prevSettings = useRef(settings);
  useEffect(() => {
    if (prevSettings.current && !settings) setRoleAssetVersion((v) => v + 1);
    prevSettings.current = settings;
  }, [settings]);
  const slugRef = useRef<string>();
  slugRef.current = slug;
  const rolesRef = useRef<Role[]>([]);
  rolesRef.current = roles;
  const current = roles.find((r) => r.slug === slug);
  // 这个角色选的皮肤，记在本地；换角色时读它自己的那一份
  const [skin, setSkinState] = useState("");
  useEffect(() => setSkinState((slug && localStorage.getItem(`yori.skin.${slug}`)) || ""), [slug]);
  const setSkin = (id: string) => {
    if (slug) localStorage.setItem(`yori.skin.${slug}`, id);
    setSkinState(id);
  };
  // 关掉设置或重载角色后重新读一遍：可能刚在角色编辑器里换过图
  const { sprites, skins, background } = useSprites(slug, skin, roleAssetVersion);
  // 会话列表：每个角色的头像和最后一条消息。发完一轮、关掉设置后各刷新一次
  const avatars = useAvatars(roles, roleAssetVersion);
  const [previews, setPreviews] = useState<Record<string, Preview>>({});
  const reloadRoles = useCallback(async () => {
    const list = await api.listRoles();
    setRoles(list);
    setRoleAssetVersion((v) => v + 1);
    // 当前角色被删掉了，就换到第一个
    setSlug((s) => (list.some((r) => r.slug === s) ? s : list[0]?.slug));
  }, []);
  useEffect(() => {
    reloadRoles().catch((e) => setError(String(e)));
  }, [reloadRoles]);
  // 生成中也可以换去看别的角色：回复绑在发出它的角色上，回复完会提示
  function nextRole() {
    if (roles.length < 2) return;
    const i = roles.findIndex((r) => r.slug === slug);
    setSlug(roles[(i + 1) % roles.length].slug);
  }

  // 窗口标题带上角色名，多开时在系统的窗口列表里分得清
  useEffect(() => {
    void getCurrentWindow()
      .setTitle(current ? `${current.name} · Yorishiro` : "Yorishiro")
      .catch(() => {});
  }, [current?.name]);

  return {
    roles,
    current,
    slug,
    setSlug,
    slugRef,
    rolesRef,
    reloadRoles,
    nextRole,
    avatars,
    previews,
    setPreviews,
    unread,
    setUnread,
    skin,
    setSkin,
    sprites,
    skins,
    background,
    settings,
    setSettings,
    error,
    setError,
  };
}
