import type { ModelSelection } from "../../generated/ipc";

export type ScopedModelSelection = {
  scope: string;
  selection: ModelSelection;
};

export function resolveComposerModel(
  scope: string,
  inFlight: ScopedModelSelection | null | undefined,
  picked: ScopedModelSelection | null,
  saved: ScopedModelSelection | null,
) {
  const override = [inFlight, picked].find((choice) => choice?.scope === scope);
  return {
    selection: override?.selection ?? (saved?.scope === scope ? saved.selection : null),
    overridesSaved: override !== undefined,
  };
}
