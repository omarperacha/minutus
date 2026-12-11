import type { ChatEffort, CatalogueModel, ModelSelection } from "../../generated/ipc";
import { capacityForModel, contextOptionsForModel, supportsExtendedQwen4Output } from "../models/availability";
import type { CapacityChoice } from "../models/availability";

type ComposerSettingsProps = {
  models: CatalogueModel[];
  model: ModelSelection | null;
  capacity: CapacityChoice;
  effort: ChatEffort | null;
  extendedOutput: boolean;
  disabled: boolean;
  loadingModel: boolean;
  onModelChange: (model: ModelSelection) => void;
  onCapacityChange: (capacity: CapacityChoice) => void;
  onEffortChange: (effort: ChatEffort | null) => void;
  onExtendedOutputChange: (extended: boolean) => void;
};

export function ComposerSettings({
  models, model, capacity, effort, extendedOutput, disabled, loadingModel,
  onModelChange, onCapacityChange, onEffortChange, onExtendedOutputChange,
}: ComposerSettingsProps) {
  const installed = models.filter((candidate) => candidate.installed && candidate.chatSelectable);
  const selected = models.find((candidate) => candidate.id === model?.modelId && candidate.version === model.modelVersion);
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
          <option value="quick">Quick</option>
          <option value="balanced">Balanced</option>
          <option value="deep">Deep</option>
        </select>
      </label>
      {supportsExtendedQwen4Output(capacity, selected) ? (
        <label className="composer-setting">
          <span>Output limit</span>
          <select
            aria-label="Output token ceiling for each model round"
            value={extendedOutput ? "extended" : "standard"}
            disabled={disabled || loadingModel || !selected?.installed}
            onChange={(event) => onExtendedOutputChange(event.target.value === "extended")}
            title="Reasoning, answers and tool calls share this ceiling. Effort can set a lower allowance for a round."
          >
            <option value="standard">Default · 4,096</option>
            <option value="extended">Extended · 8,192</option>
          </select>
        </label>
      ) : null}
    </div>
  );
}
