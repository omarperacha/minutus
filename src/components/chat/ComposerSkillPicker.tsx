import { invoke } from "@tauri-apps/api/core";
import { useEffect, useState } from "react";
import type { InstalledSkill } from "../../generated/ipc";

type Props = {
  selected: InstalledSkill | null;
  visible: boolean;
  disabled: boolean;
  onSelect: (skill: InstalledSkill | null) => void;
};

export function ComposerSkillPicker({ selected, visible, disabled, onSelect }: Props) {
  const [installed, setInstalled] = useState<InstalledSkill[]>([]);
  useEffect(() => {
    if (!visible) return;
    let current = true;
    void invoke<InstalledSkill[]>("list_skills")
      .then((skills) => {
        if (current) setInstalled(skills.filter((skill) => skill.enabled));
      })
      .catch(() => {
        if (current) setInstalled([]);
      });
    return () => { current = false; };
  }, [visible]);

  if (selected) {
    return (
      <span className="composer-setting composer-skill-chip" aria-label={`Skill for the next message: ${selected.details.name}`}>
        <span>Skill</span>
        <strong>{selected.details.name}</strong>
        <button type="button" aria-label={`Clear ${selected.details.name} skill`} disabled={disabled} onClick={() => onSelect(null)}>×</button>
      </span>
    );
  }
  if (installed.length === 0) return null;

  return (
    <label className="composer-setting">
      <span>Skill</span>
      <select aria-label="Skill for the next message" value="" disabled={disabled} onChange={(event) => {
        const skill = installed.find((item) => item.id === event.target.value);
        if (skill) onSelect(skill);
      }}>
        <option value="">Choose skill</option>
        {installed.map((skill) => (
          <option key={skill.id} value={skill.id} title={skill.details.description}>{skill.details.name}</option>
        ))}
      </select>
    </label>
  );
}
