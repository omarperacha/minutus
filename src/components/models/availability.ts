import type { CatalogueModel } from "../../generated/ipc";

export const EXTRA_LARGE_CONTEXT_TOKENS = 131_072;
export const contextCapacities = [
  { key: "small", tokens: 16_384, label: "Small · 16k" },
  { key: "default", tokens: 32_768, label: "Default · 32k" },
  { key: "large", tokens: 65_536, label: "Large · 64k" },
  { key: "extraLarge", tokens: EXTRA_LARGE_CONTEXT_TOKENS, label: "Extra large · 128k" },
] as const;
export type CapacityChoice = typeof contextCapacities[number]["key"] | "max";

export function contextTokensForModel(capacity: CapacityChoice, modelLimit: number): number | null {
  if (capacity === "default") return null;
  const requested = contextCapacities.find((item) => item.key === capacity)?.tokens ?? modelLimit;
  return Math.min(requested, modelLimit);
}

export function capacityForModel(capacity: CapacityChoice, modelLimit: number): CapacityChoice {
  const tokens = contextTokensForModel(capacity, modelLimit);
  if (tokens === null) return "default";
  return contextCapacities.find((item) => item.tokens === tokens)?.key ?? "max";
}

export function modelAvailabilityLabel(model: Pick<CatalogueModel, "registrationState">): string {
  switch (model.registrationState) {
    case "incomplete": return "Setup incomplete — required modules missing";
    case "available": return "Available";
    case "unavailable": return "Unavailable — file missing or inaccessible";
    case "verificationFailed": return "Verification failed — files changed";
    default: return "Not installed";
  }
}

export function localFileActionLabel(model: Pick<CatalogueModel, "registrationState">): string | null {
  if (model.registrationState === "available") return null;
  return model.registrationState === "unavailable" || model.registrationState === "verificationFailed"
    ? "Locate files…" : "Import from local files";
}
