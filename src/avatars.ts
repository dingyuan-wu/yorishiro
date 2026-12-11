import { useEffect, useState } from "react";
import { api } from "./api";

/** 每个角色的头像：有 `avatar.png` 的才有，其余的在列表里显示名字的第一个字 */
export function useAvatars(roles: { slug: string }[], refresh: unknown): Record<string, string> {
  const [avatars, setAvatars] = useState<Record<string, string>>({});
  useEffect(() => {
    let live = true;
    const urls: string[] = [];
    (async () => {
      const out: Record<string, string> = {};
      for (const r of roles) {
        if (!(await api.roleFiles(r.slug)).includes("avatar.png")) continue;
        const url = URL.createObjectURL(new Blob([await api.readRoleFile(r.slug, "avatar.png")], { type: "image/png" }));
        urls.push(url);
        out[r.slug] = url;
      }
      if (live) setAvatars(out);
      else urls.forEach((u) => URL.revokeObjectURL(u));
    })().catch(() => {});
    return () => {
      live = false;
      urls.forEach((u) => URL.revokeObjectURL(u));
    };
  }, [roles, refresh]);
  return avatars;
}
