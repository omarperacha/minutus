import type { CatalogueModel } from "../../generated/ipc";

export const EXTRA_LARGE_CONTEXT_TOKENS = 131_072;
const standardCapacities = [
  { key: "small", tokens: 16_384, label: "Small · 16k" },
  { key: "default", tokens: 32_768, label: "Default · 32k" },
  { key: "large", tokens: 65_536, label: "Large · 64k" },
  { key: "extraLarge", tokens: EXTRA_LARGE_CONTEXT_TOKENS, label: "Extra large · 128k" },
] as const;
const qwen4Capacities = [
  { key: "256k", tokens: 262_144, label: "Super · 256k" },
  { key: "512k", tokens: 524_288, label: "Ultra · 512k" },
  { key: "1m", tokens: 1_048_576, label: "Max · 1M" },
] as const;
export type CapacityChoice = typeof standardCapacities[number]["key"] | typeof qwen4Capacities[number]["key"] | "max";
type ContextModel = Pick<CatalogueModel, "id" | "contextLimitTokens">;

const isQwen4 = (model: ContextModel | undefined) => model?.id === "qwen/qwen4-35b-a3b";

export function contextOptionsForModel(model: ContextModel | undefined) {
  const modelLimit = model?.contextLimitTokens ?? EXTRA_LARGE_CONTEXT_TOKENS;
  const options = isQwen4(model) ? [...standardCapacities, ...qwen4Capacities] : [...standardCapacities];
  const available: { key: CapacityChoice; tokens: number; label: string }[] =
    options.filter((item) => item.tokens <= modelLimit);
  if (!isQwen4(model) && modelLimit > EXTRA_LARGE_CONTEXT_TOKENS) {
    available.push({ key: "max", tokens: modelLimit, label: `Max · ${Math.round(modelLimit / 1024)}k` });
  }
  return available;
}

export function savedContextCapacity(value: unknown): CapacityChoice {
  if (value === 16_384) return "small";
  if (value === 49_152) return "large";
  if (value === EXTRA_LARGE_CONTEXT_TOKENS) return "extraLarge";
  if (value === 65_536 || value === "max") return "max";
  return [...standardCapacities, ...qwen4Capacities].find((item) => item.key === value)?.key ?? "default";
}

export function contextTokensForModel(capacity: CapacityChoice, model: ContextModel | undefined): number | null {
  if (capacity === "default") return null;
  const modelLimit = model?.contextLimitTokens ?? EXTRA_LARGE_CONTEXT_TOKENS;
  const requested = [...standardCapacities, ...qwen4Capacities].find((item) => item.key === capacity)?.tokens
    ?? (isQwen4(model) ? 262_144 : modelLimit);
  return Math.min(requested, modelLimit);
}

export function capacityForModel(capacity: CapacityChoice, model: ContextModel | undefined): CapacityChoice {
  const tokens = contextTokensForModel(capacity, model);
  if (tokens === null) return "default";
  return contextOptionsForModel(model).find((item) => item.tokens === tokens)?.key ?? "default";
}

export function supportsExtendedQwen4Output(capacity: CapacityChoice, model: ContextModel | undefined): boolean {
  return isQwen4(model) && (contextTokensForModel(capacity, model) ?? 0) >= 65_536;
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
