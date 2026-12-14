import { ReactNode } from "react";
import type { ConfigPatch } from "./api";
export type Save = (patch: ConfigPatch) => Promise<boolean>;
export function Switch({ on, label, onChange }: { on: boolean; label: string; onChange: (on: boolean) => void }) {
  return <button className="sw" aria-pressed={on} aria-label={label} onClick={() => onChange(!on)} />;
}

export function Row({ title, note, children }: { title: ReactNode; note?: ReactNode; children?: ReactNode }) {
  return (
    <div className="row">
      <div>
        <b>{title}</b>
        {note && <small>{note}</small>}
      </div>
      {children}
    </div>
  );
}
