export type SkillImportRequest =
  | { kind: "github"; url: string }
  | { kind: "source" };

export function skillImportRequest(text: string): SkillImportRequest | null {
  const match = /^(?:please\s+)?(?:add|install)(?:\s+(?:this|a|the))?\s+skill(?=$|[\s:,.])\s*[:,.]?\s*(.*)$/i.exec(text.trim());
  if (!match) return null;
  if (match[1].length === 0) return { kind: "source" };
  // An ordinary sentence mentioning an add operation stays a chat message.
  if (!/^(?:from\s+)?<?https?:\/\//iu.test(match[1])) return null;
  const links = match[1].match(/https?:\/\/[^\s<>]+/giu) ?? [];
  if (links.length !== 1) return { kind: "source" };
  const url = links[0].replace(/[.,]+$/u, "");
  try {
    const parsed = new URL(url);
    return parsed.protocol === "https:" && parsed.hostname === "github.com"
      ? { kind: "github", url }
      : { kind: "source" };
  } catch {
    return { kind: "source" };
  }
}
