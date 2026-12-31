import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useEffect, useState } from "react";
import type { ReactNode } from "react";
import type { CatalogueModel, CatalogueModule, ExternalModelProgress } from "../../generated/ipc";
import { modelFileErrorMessage } from "./modelFileErrors";
import { moduleSetupReadiness, moduleStatusLabel } from "./moduleReadiness";

type Props = {
  model: CatalogueModel; disabled: boolean; onChanged: () => Promise<void>; children?: ReactNode;
  settings?: boolean; setupActive?: boolean; onSetupStarted?: () => void; onSetupFinished?: () => void; onBusyChange?: (busy: boolean) => void;
};
type Operation = { artifactId: string | null; kind: "import" | "download"; bundle: boolean };

function formatBytes(bytes: number) {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  return `${bytes.toLocaleString()} B`;
}

export function ModelFileActions({ model, disabled, onChanged, children, settings = false, setupActive = false, onSetupStarted, onSetupFinished, onBusyChange }: Props) {
  const [locallyExpanded, setExpanded] = useState(false);
  const expanded = locallyExpanded || (!settings && (setupActive || model.externalFiles));
  const [operation, setOperation] = useState<Operation | null>(null);
  const [removing, setRemoving] = useState(false);
  const [progress, setProgress] = useState<ExternalModelProgress | null>(null);
  const [completedDownloads, setCompletedDownloads] = useState<string[]>([]);
  const [error, setError] = useState<string | null>(null);
  const [bundleSubmitted, setBundleSubmitted] = useState(false);
  const [cancelRequested, setCancelRequested] = useState(false);
  const busy = operation !== null || removing;
  const readiness = moduleSetupReadiness(model.modules);
  const inkling = model.id === "thinkingmachines/inkling-2-mini";
  const setupReady = model.requiredModuleDownload ? readiness.requiredReady : readiness.allReady;
  const missingModules = model.modules.filter((module) => module.registrationState !== "available");
  const missingRequired = missingModules.filter((module) => module.required);
  const selection = { modelId: model.id, modelVersion: model.version };

  useEffect(() => {
    if (expanded && !busy && setupReady && onSetupFinished) onSetupFinished();
  }, [expanded, busy, setupReady, onSetupFinished]);

  async function run(modules: CatalogueModule | CatalogueModule[], kind: Operation["kind"], bundle = false) {
    if (busy || disabled) return;
    const pending = Array.isArray(modules) ? modules : [modules];
    if (pending.length === 0) return;
    onSetupStarted?.();
    onBusyChange?.(true);
    setOperation({ artifactId: bundle ? null : pending[0].artifactId, kind, bundle });
    setError(null);
    setProgress(null);
    setCompletedDownloads([]);
    setCancelRequested(false);
    let activeId = bundle ? null : pending[0].artifactId;
    let unlisten: (() => void) | undefined;
    try {
      unlisten = await listen<ExternalModelProgress>("external-model-progress", ({ payload }) => {
        if (payload.modelId !== model.id || payload.modelVersion !== model.version) return;
        if (!bundle && activeId !== payload.artifactId) return;
        if (bundle && activeId && activeId !== payload.artifactId) {
          const completedId = activeId;
          setCompletedDownloads((previous) => [...previous, completedId]);
        }
        activeId = payload.artifactId;
        setOperation({ artifactId: activeId, kind, bundle });
        setProgress(payload);
      });
      if (bundle) {
        const download = invoke("download_model_module", { selection, artifactId: null });
        setBundleSubmitted(true);
        await download;
      } else for (const module of pending) {
        activeId = module.artifactId;
        setOperation({ artifactId: activeId, kind, bundle });
        setProgress(null);
        if (kind === "import") {
          if (!(await invoke<boolean>("register_external_model", { selection, artifactId: module.artifactId }))) break;
        } else {
          await invoke("download_model_module", { selection, artifactId: module.artifactId });
        }
        await onChanged();
      }
    } catch (failure) {
      const module = model.modules.find((entry) => entry.artifactId === activeId);
      const cancelled = typeof failure === "object" && failure !== null && "code" in failure && failure.code === "cancelled";
      setError(cancelled ? "Download paused. Retry to resume from retained files." : `${module ? `${module.displayName} — ` : ""}${modelFileErrorMessage(failure)}`);
    } finally {
      unlisten?.();
      setBundleSubmitted(false);
      await onChanged().catch(() => setError("Could not refresh module availability. Reopen Settings to retry."));
      setOperation(null);
      setProgress(null);
      setCompletedDownloads([]);
      setCancelRequested(false);
      onBusyChange?.(false);
    }
  }

  async function cancelDownload() {
    setCancelRequested(true);
    try {
      if (!(await invoke<boolean>("cancel_model_download"))) setCancelRequested(false);
    }
    catch (failure) {
      setCancelRequested(false);
      setError(modelFileErrorMessage(failure));
    }
  }

  async function remove() {
    if (busy || disabled) return;
    setRemoving(true);
    setError(null);
    onBusyChange?.(true);
    try { await invoke("forget_external_model", { selection }); }
    catch (failure) { setError(modelFileErrorMessage(failure)); }
    finally {
      await onChanged().catch(() => setError("Could not refresh module availability."));
      setRemoving(false);
      onBusyChange?.(false);
    }
  }

  if (!model.localImportSupported) return children ? <div className="model-import">{children}</div> : null;
  if (settings && !model.multipart && model.installed && readiness.allReady && !model.externalFiles && !expanded) return null;
  return <div className="model-import model-file-actions">
    {inkling ? (
      <p className="phase-note">
        Model by Thinking Machines Lab. GGUF conversion by ggml-org.{" "}
        <a className="text-action" href={model.licenseUrl} target="_blank" rel="noreferrer">Model licence</a>
        {" · "}
        <a className="text-action" href={model.usagePolicyUrl} target="_blank" rel="noreferrer">Acceptable Use Policy</a>
      </p>
    ) : null}
    {expanded ? <div className="model-module-list" aria-label="Model setup modules">
      {model.modules.map((module) => {
        const completed = completedDownloads.includes(module.artifactId);
        const ready = completed || module.registrationState === "available";
        const active = operation?.artifactId === module.artifactId;
        return <section className="model-module" key={module.artifactId} aria-label={`${module.displayName} — ${module.required ? "Required" : "Optional"}`}>
          <div className="model-module-heading">
            <strong>{module.displayName}</strong>
            <span className="model-module-requirement" data-required={module.required}>{module.required ? "Required" : "Optional"}</span>
          </div>
          <small className="model-module-filename">{module.fileName}</small>
          <span className={ready ? "setting-status configured" : "setting-status"} role="status">
            {active ? progress ? progress.phase === "downloading" ? "Downloading…" : progress.phase === "installing" ? "Saving verified file…" : "Verifying SHA-256…" : operation?.kind === "import" ? "Choose this module’s file…" : "Preparing download…" : completed ? "Downloaded · Verified" : moduleStatusLabel(module)}
          </span>
          {!ready ? <div className="model-module-actions">
            <button className="secondary-action" type="button" disabled={disabled || busy} onClick={() => void run(module, "import")}>
              {module.registrationState === "unavailable" || module.registrationState === "verificationFailed" ? "Locate local files" : "Import from local files"}
            </button>
            {model.downloadSupported ? <button className="secondary-action" type="button" disabled={disabled || busy} onClick={() => void run(module, "download")} aria-label={`Download ${module.displayName} — ${module.required ? "Required" : "Optional"}`}>
              Download · {formatBytes(module.downloadBytes)}
            </button> : null}
          </div> : null}
          {active && progress ? <>
            <progress aria-label={`${module.displayName} ${progress.phase}`} max={progress.totalBytes} value={progress.verifiedBytes} />
            <small>{formatBytes(progress.verifiedBytes)} / {formatBytes(progress.totalBytes)}</small>
          </> : null}
        </section>;
      })}
      {operation?.bundle ? <div className="download-progress" role="status">
        {progress ? <>
          <span>Bundle download · {formatBytes(progress.aggregateBytes)} / {formatBytes(progress.aggregateTotalBytes)}</span>
          <progress aria-label="Bundle download" value={progress.aggregateBytes} max={progress.aggregateTotalBytes} />
        </> : <span>Preparing bundle download…</span>}
      </div> : null}
      {operation?.kind === "download" ? <button className="secondary-action" type="button" disabled={cancelRequested || !(progress || bundleSubmitted)} onClick={() => void cancelDownload()}>{cancelRequested ? "Pausing…" : "Cancel and keep progress"}</button> : null}
      <p className="phase-note">{model.multipart ? "Setup requires all three weight shards and the matching image projector. Imported files stay in place." : inkling ? "Setup requires the model and its matching BF16 image projector. Imported files stay in place." : "Every Required module must be verified to finish setup. Optional modules can be added later in Settings. Imported files stay in place and are never copied, moved or deleted."}</p>
    </div> : null}
    <div className="model-file-action-buttons">
      {!busy && !expanded ? children : null}
      {!expanded && model.downloadSupported && model.requiredModuleDownload && !readiness.requiredReady && model.providerAvailable ? (
        <button className={settings ? "secondary-action" : "primary-action"} type="button" disabled={disabled || busy}
          onClick={() => { setExpanded(true); void run(missingRequired, "download", true); }}>Download</button>
      ) : null}
      {!expanded && (model.multipart || !settings || !model.installed || !readiness.allReady) ? <button className="secondary-action" type="button" disabled={disabled || busy} onClick={() => { onSetupStarted?.(); setExpanded(true); }}>{model.installed ? "Manage modules" : "Import local files"}</button> : null}
      {settings && expanded ? <button className="secondary-action" type="button" disabled={disabled || busy} onClick={() => setExpanded(false)}>Done</button> : null}
      {expanded && model.downloadSupported && model.requiredModuleDownload && !readiness.requiredReady && model.providerAvailable ? <button className="primary-action" type="button" disabled={disabled || busy} onClick={() => void run(missingRequired, "download", true)}>Download required files</button> : null}
      {expanded && onSetupFinished ? <>
        {model.downloadSupported && !model.requiredModuleDownload && missingModules.some((module) => !module.required) ? <button className="primary-action" type="button" disabled={disabled || busy} onClick={() => void run(missingModules, "download")}>Download all modules</button> : null}
        {(readiness.requiredReady || (model.downloadSupported && !model.requiredModuleDownload)) ? <button className="primary-action" type="button" disabled={disabled || busy} onClick={() => readiness.requiredReady ? onSetupFinished() : void run(missingRequired, "download")}>{readiness.requiredReady ? "Finish setup" : "Download required modules"}</button> : null}
      </> : null}
      {settings && (model.multipart ? expanded && model.registrationState !== "notInstalled" : model.externalFiles) ? <button className="secondary-action" type="button" disabled={disabled || busy} onClick={() => void remove()}>Remove from Minutus</button> : null}
    </div>
    {error ? <p className="download-error" role="alert">{error}</p> : null}
  </div>;
}
