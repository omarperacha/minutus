import type { CatalogueModel } from "../../generated/ipc";

export function settingsCatalogueOrder<T extends Pick<CatalogueModel, "id">>(models: readonly T[]): readonly T[] {
  const glimmerIndex = models.findIndex((model) => model.id === "meta-models/muse-glimmer-1.5-30b");
  const inklingIndex = models.findIndex((model) => model.id === "thinkingmachines/inkling-2-mini");
  if (inklingIndex < 0 || glimmerIndex <= inklingIndex) return models;

  const ordered = [...models];
  const [glimmer] = ordered.splice(glimmerIndex, 1);
  ordered.splice(inklingIndex, 0, glimmer);
  return ordered;
}
