import { useEffect, useRef, useState } from "react";
import { api } from "./api";

/** 每个角色的头像：有 `avatar.png` 的才有，其余的在列表里显示名字的第一个字 */
export function useAvatars(roles: { slug: string }[], refresh: unknown): Record<string, string> {
  const [avatars, setAvatars] = useState<Record<string, string>>({});
  const held = useRef<string[]>([]);
  const roleKey = roles.map((r) => r.slug).join("\0");

  useEffect(() => () => {
    held.current.forEach((u) => URL.revokeObjectURL(u));
    held.current = [];
  }, []);

  useEffect(() => {
    const slugs = roleKey ? roleKey.split("\0") : [];
    if (!slugs.length) {
      setAvatars({});
      held.current.forEach((u) => URL.revokeObjectURL(u));
      held.current = [];
      return;
    }
    let live = true;
    const urls: string[] = [];
    (async () => {
      const pairs = await Promise.all(
        slugs.map(async (slug) => {
          try {
            if (!(await api.roleFiles(slug)).includes("avatar.png")) return null;
            const bytes = await api.readRoleFile(slug, "avatar.png");
            return [slug, bytes] as const;
          } catch {
            return null;
          }
        }),
      );
      if (!live) return;
      const out: Record<string, string> = {};
      for (const pair of pairs) {
        if (!pair) continue;
        const [slug, bytes] = pair;
        const url = URL.createObjectURL(new Blob([bytes], { type: "image/png" }));
        urls.push(url);
        out[slug] = url;
      }
      const prev = held.current;
      held.current = urls;
      setAvatars(out);
      prev.forEach((u) => URL.revokeObjectURL(u));
    })().catch(() => {
      urls.forEach((u) => URL.revokeObjectURL(u));
    });
    return () => {
      live = false;
    };
  }, [roleKey, refresh]);
  return avatars;
}
