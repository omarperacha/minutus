import type { ChatEffort, CatalogueModel, ModelSelection } from "../../generated/ipc";
import { capacityForModel, contextOptionsForModel } from "../models/availability";
import type { CapacityChoice } from "../models/availability";

type ComposerSettingsProps = {
  models: CatalogueModel[];
  model: ModelSelection | null;
  capacity: CapacityChoice;
  effort: ChatEffort | null;
  disabled: boolean;
  loadingModel: boolean;
  onModelChange: (model: ModelSelection) => void;
  onCapacityChange: (capacity: CapacityChoice) => void;
  onEffortChange: (effort: ChatEffort | null) => void;
};

export function ComposerSettings({
  models, model, capacity, effort, disabled, loadingModel,
  onModelChange, onCapacityChange, onEffortChange,
}: ComposerSettingsProps) {
  const installed = models.filter((candidate) => candidate.installed && candidate.chatSelectable);
  const selected = models.find((candidate) => candidate.id === model?.modelId && candidate.version === model.modelVersion);
  const glimmer15 = selected?.id === "meta-models/muse-glimmer-1.5-30b";
  const visibleCapacity = capacityForModel(capacity, selected);
  return (
    <div className="composer-settings" aria-label="Settings for the next response">
      <label className="composer-setting composer-model-setting">
        <span>Model</span>
        <select
          aria-label="Model for the next response"
          value={model ? `${model.modelId}@${model.modelVersion}` : ""}
          disabled={disabled || loadingModel || installed.length === 0}
          onChange={(event) => {
            const chosen = installed.find((candidate) => `${candidate.id}@${candidate.version}` === event.target.value);
            if (chosen) onModelChange({ modelId: chosen.id, modelVersion: chosen.version });
          }}
        >
          {model === null ? <option value="">{loadingModel ? "Loading…" : "Select model"}</option> : null}
          {model && (!selected?.installed || !selected.chatSelectable) ? <option disabled value={`${model.modelId}@${model.modelVersion}`}>{selected?.displayName ?? "Saved model"} · Unavailable</option> : null}
          {installed.map((candidate) => (
            <option key={`${candidate.id}@${candidate.version}`} value={`${candidate.id}@${candidate.version}`}>
              {candidate.displayName}
            </option>
          ))}
        </select>
      </label>
      <label className="composer-setting">
        <span>Capacity</span>
        <select
          aria-label="Context capacity for the next response"
          value={visibleCapacity}
          disabled={disabled || loadingModel || !selected}
          onChange={(event) => onCapacityChange(event.target.value as CapacityChoice)}
          title="Total room for instructions, history, sources and response. Longer prompts use more memory and take longer to process."
        >
          {contextOptionsForModel(selected).map((item) => (
            <option key={item.key} value={item.key}>{item.label}</option>
          ))}
        </select>
      </label>
      <label className="composer-setting">
        <span>Effort</span>
        <select
          aria-label="Reasoning effort for the next response"
          value={effort ?? "auto"}
          disabled={disabled}
          onChange={(event) => onEffortChange(event.target.value === "auto" ? null : event.target.value as ChatEffort)}
          title="Sets model reasoning guidance and the per-round output allowance. Thinking shares that allowance with answers and tool calls."
        >
          <option value="auto">Auto</option>
          <option value="quick">{glimmer15 ? "Low" : "Quick"}</option>
          <option value="balanced">{glimmer15 ? "Medium" : "Balanced"}</option>
          <option value="deep">{glimmer15 ? "High" : "Deep"}</option>
        </select>
      </label>
    </div>
  );
}
