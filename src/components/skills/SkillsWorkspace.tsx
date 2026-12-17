import { invoke } from "@tauri-apps/api/core";
import { useEffect, useRef, useState } from "react";
import type {
  InspectedSkill, InstalledSkill, SkillDetails, SkillGitHubImport, SkillGitHubSelection, SkillPreview,
} from "../../generated/ipc";
import type { SkillImportRequest } from "./importRequest";
import "../../styles/skills.css";

type ReviewState =
  | { kind: "preview"; value: SkillPreview }
  | { kind: "selection"; value: SkillGitHubSelection };

function reviewId(review: ReviewState): string {
  return review.kind === "preview" ? review.value.reviewId : review.value.discoveryId;
}

function discard(id: string): void {
  void invoke("discard_skill_review", { id }).catch(() => {});
}

function message(error: unknown): string {
  if (typeof error === "object" && error !== null && "message" in error && typeof error.message === "string") {
    return error.message;
  }
  return "Minutus could not complete the skill operation.";
}

function SkillMetadata({ details }: { details: SkillDetails }) {
  const { source } = details;
  const ignored = details.ignoredFields.filter((field) => field !== "disable-model-invocation");
  return (
    <>
      <p>{details.description}</p>
      <dl className="skills-metadata">
        <dt>Source</dt><dd>{source.kind === "gitHub" ? `${source.repository}${source.folder ? ` / ${source.folder}` : ""}` : source.folder}</dd>
        {source.kind === "gitHub" ? <><dt>Commit</dt><dd><code>{source.commit}</code></dd></> : null}
        <dt>Snapshot</dt><dd><code>{details.revision}</code></dd>
        {details.license ? <><dt>License</dt><dd>{details.license}</dd></> : null}
        {details.compatibility ? <><dt>Requirements</dt><dd>{details.compatibility}</dd></> : null}
        {details.hasScripts ? <><dt>Scripts</dt><dd>Bundled scripts are currently unavailable to run.</dd></> : null}
        {ignored.length ? <><dt>Ignored settings</dt><dd>{ignored.join(", ")}</dd></> : null}
      </dl>
    </>
  );
}

export function SkillsWorkspace({ request }: { request: SkillImportRequest | null }) {
  const [installed, setInstalled] = useState<InstalledSkill[] | "loading" | "unavailable">("loading");
  const [url, setUrl] = useState("");
  const [showGitHub, setShowGitHub] = useState(request !== null);
  const [review, setReview] = useState<ReviewState | null>(null);
  const [inspected, setInspected] = useState<InspectedSkill | null>(null);
  const [removal, setRemoval] = useState<InstalledSkill | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const loading = installed === "loading";
  const importDisabled = loading || busy;
  const mounted = useRef(false);
  const operation = useRef(false);
  const pending = useRef<string | null>(null);
  const listVersion = useRef(0);
  const consumedRequest = useRef<SkillImportRequest | null>(null);

  function displayReview(next: ReviewState) {
    const id = reviewId(next);
    if (!mounted.current) {
      discard(id);
      return;
    }
    pending.current = id;
    setInspected(null);
    setReview(next);
  }

  async function refresh() {
    const version = ++listVersion.current;
    try {
      const skills = await invoke<InstalledSkill[]>("list_skills");
      if (mounted.current && version === listVersion.current) setInstalled(skills);
    } catch (reason) {
      if (mounted.current && version === listVersion.current) {
        setInstalled((current) => current === "loading" ? "unavailable" : current);
        throw reason;
      }
    }
  }

  async function run(action: () => Promise<void>) {
    if (operation.current) return;
    operation.current = true;
    setBusy(true);
    setError(null);
    try {
      await action();
    } catch (reason) {
      if (mounted.current) setError(message(reason));
    } finally {
      operation.current = false;
      if (mounted.current) setBusy(false);
    }
  }

  function cancelReview() {
    if (pending.current) discard(pending.current);
    pending.current = null;
    setReview(null);
  }

  async function openGitHub(source: string) {
    cancelReview();
    setInspected(null);
    const result = await invoke<SkillGitHubImport>("stage_skill_github", { url: source });
    displayReview(result);
  }

  useEffect(() => {
    mounted.current = true;
    void refresh().catch((reason: unknown) => {
      if (mounted.current) setError(message(reason));
    });
    return () => {
      mounted.current = false;
      if (pending.current) discard(pending.current);
      pending.current = null;
    };
  }, []);

  useEffect(() => {
    if (loading || !request || consumedRequest.current === request) return;
    consumedRequest.current = request;
    if (request.kind === "github") {
      setUrl(request.url);
      void run(() => openGitHub(request.url));
    }
    // The request originates in a user send action and is consumed once.
  }, [loading, request]);

  function importFolder() {
    void run(async () => {
      cancelReview();
      setInspected(null);
      const result = await invoke<SkillPreview | null>("pick_skill_folder");
      if (result) displayReview({ kind: "preview", value: result });
    });
  }

  function change(skill: InstalledSkill, enabled: boolean, explicitOnly: boolean) {
    void run(async () => {
      await invoke("set_skill_availability", { id: skill.id, revision: skill.details.revision, enabled, explicitOnly });
      await refresh();
    });
  }

  return (
    <section className="model-management skills-workspace" aria-labelledby="skills-title">
      <header className="model-management-header skills-heading">
        <h1 id="skills-title">Skills</h1>
        <div className="skills-actions">
          <button type="button" className="secondary-action" disabled={importDisabled} onClick={importFolder}>Import Folder</button>
          <button type="button" className="secondary-action" disabled={importDisabled} aria-expanded={showGitHub} onClick={() => setShowGitHub(!showGitHub)}>Add from GitHub</button>
        </div>
      </header>
      {showGitHub ? (
        <form className="app-settings-section app-settings-section-body skills-source-form" onSubmit={(event) => {
          event.preventDefault();
          if (!importDisabled && url.trim()) void run(() => openGitHub(url.trim()));
        }}>
          <label htmlFor="skill-source-url">Public GitHub link</label>
          <div className="skills-actions">
            <input id="skill-source-url" type="url" value={url} maxLength={2048} onChange={(event) => setUrl(event.target.value)} placeholder="https://github.com/owner/repo" disabled={importDisabled} required />
            <button className="secondary-action" type="submit" disabled={importDisabled || !url.trim()}>Find Skills</button>
          </div>
          {request?.kind === "source" ? <p>Enter one GitHub link or choose Import Folder.</p> : null}
        </form>
      ) : null}
      {error ? <p className="download-error" role="alert">{error}</p> : null}
      {review?.kind === "selection" ? (
        <section className="app-settings-section" aria-labelledby="skill-selection-title">
          <header className="app-settings-section-heading"><h2 id="skill-selection-title">Choose a skill</h2></header>
          <div className="app-settings-section-body skills-panel-body">
            <p>{review.value.repository} · <code>{review.value.commit}</code></p>
            <ul className="skills-candidates">
              {review.value.folders.map((folder) => <li key={folder}>
                <button type="button" className="secondary-action" disabled={busy} onClick={() => void run(async () => {
                  const result = await invoke<SkillPreview>("stage_skill_github_candidate", { discoveryId: review.value.discoveryId, folder });
                  displayReview({ kind: "preview", value: result });
                })}>{folder || "Repository root"}</button>
              </li>)}
            </ul>
          </div>
          <div className="app-settings-actions">
            <button type="button" className="text-action" disabled={busy} onClick={cancelReview}>Cancel</button>
          </div>
        </section>
      ) : null}
      {review?.kind === "preview" ? (
        <section className="app-settings-section" aria-labelledby="skill-review-title">
          <header className="app-settings-section-heading"><h2 id="skill-review-title">Review {review.value.details.name}</h2></header>
          <div className="app-settings-section-body skills-panel-body">
            <SkillMetadata details={review.value.details} />
            <p>{review.value.details.authorExplicitOnly || review.value.replaces?.explicitOnly
                ? "Available only when named in chat." : "Eligible for automatic selection when enabled."}</p>
            {review.value.replaces ? <p>This install replaces the current snapshot of {review.value.replaces.details.name} and preserves its settings.</p> : null}
            <pre className="skills-instructions" tabIndex={0} aria-label="Skill instructions">{review.value.instructions}</pre>
          </div>
          <div className="app-settings-actions">
            <button type="button" className="secondary-action" disabled={busy} onClick={() => void run(async () => {
              await invoke("confirm_skill_install", { reviewId: review.value.reviewId, replace: review.value.replaces !== null });
              pending.current = null;
              setReview(null);
              await refresh();
            })}>{review.value.replaces ? "Replace Skill" : "Install Skill"}</button>
            <button type="button" className="text-action" disabled={busy} onClick={cancelReview}>Cancel</button>
          </div>
        </section>
      ) : null}
      {inspected ? (
        <section className="app-settings-section" aria-labelledby="skill-inspection-title">
          <header className="app-settings-section-heading"><h2 id="skill-inspection-title">{inspected.installed.details.name}</h2></header>
          <div className="app-settings-section-body skills-panel-body">
            <SkillMetadata details={inspected.installed.details} />
            <pre className="skills-instructions" tabIndex={0} aria-label="Skill instructions">{inspected.instructions}</pre>
          </div>
          <div className="app-settings-actions">
            <button type="button" className="text-action" onClick={() => setInspected(null)}>Close</button>
          </div>
        </section>
      ) : null}
      <section aria-labelledby="installed-skills-title">
        <header className="model-management-subheading"><h2 id="installed-skills-title">Installed skills</h2></header>
        {loading || busy ? <p className="phase-note" role="status">{loading ? "Loading skills…" : "Working…"}</p> : null}
        <div className="model-management-list" aria-busy={importDisabled}>
          {Array.isArray(installed) && installed.length === 0 && !busy ? <p className="phase-note">No skills installed.</p> : null}
          {Array.isArray(installed) && installed.map((skill) => (
            <article className="managed-model-card" key={skill.id}>
              <header className="managed-model-heading"><h3>{skill.details.name}</h3></header>
              <div className="managed-model-body"><p>{skill.details.description}</p></div>
              <div className="app-settings-actions skills-settings-actions">
                <label><input type="checkbox" checked={skill.enabled} disabled={busy} onChange={(event) => change(skill, event.target.checked, skill.explicitOnly)} /> Enabled</label>
                <label><input type="checkbox" checked={skill.explicitOnly || skill.details.authorExplicitOnly} disabled={busy || skill.details.authorExplicitOnly} onChange={(event) => change(skill, skill.enabled, event.target.checked)} /> Only when named in chat</label>
                <button type="button" className="secondary-action" disabled={busy} onClick={() => void run(async () => {
                  cancelReview();
                  setInspected(await invoke<InspectedSkill>("inspect_skill", { id: skill.id, revision: skill.details.revision }));
                })}>Inspect</button>
                <button type="button" className="text-action danger-action" disabled={busy} onClick={() => setRemoval(skill)}>Remove</button>
              </div>
              {removal?.id === skill.id ? (
                <div className="app-settings-actions inline-confirmation skills-settings-actions" role="group" aria-label={`Remove ${skill.details.name}`}>
                  <span>Remove {skill.details.name} from Minutus?</span>
                  <button type="button" disabled={busy} onClick={() => void run(async () => {
                    await invoke("remove_skill", { id: removal.id, revision: removal.details.revision });
                    if (inspected?.installed.id === removal.id) setInspected(null);
                    setRemoval(null);
                    await refresh();
                  })}>Confirm Removal</button>
                  <button type="button" disabled={busy} onClick={() => setRemoval(null)}>Cancel</button>
                </div>
              ) : null}
            </article>
          ))}
        </div>
      </section>
    </section>
  );
}
