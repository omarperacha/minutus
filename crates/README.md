# Minutus Rust workspace

This directory contains the Rust business logic and privileged boundaries for
Zeta. The Tauri desktop host in `src-tauri/` provides native composition and
presentation.

## Dependency direction

~~~text
app-core (composition root)
├── agent-core
├── computation-runtime
├── audio-runtime (portable microphone capture)
├── app-storage ────────────> ipc-types
├── model-runtime  (chat inference and independent ASR model storage)
├── permissions <── filesystem-tools
├── audit-log
├── wallet-core ────────────┐
├── transaction-policy <────┴── x402-client
├── chain-evm <──────────── x402-client
│   ├── evm-simulation (isolated execution and trusted proof-backed replay)
│   │   └── worker-transport (packaged isolated process lifetime)
│   └── solidity-compilation (isolated exact source reproduction)
│       └── worker-transport
├── web-retrieval
└── ipc-types
~~~

The diagram describes composition, not authority transfer. The manifests are
the enforceable dependency graph:

- "app-core" is the Rust composition root and may depend on all subsystems.
- "app-storage" owns SQLite, migrations and ordinary local records. It is
  reachable only through Rust composition and has no frontend or vault API.
- "ipc-types" is a dependency-free domain leaf apart from serialisation and
  binding generation; it defines frontend-safe values but no capabilities.
- "filesystem-tools" depends only on capability decisions from "permissions".
- "x402-client" may construct EVM payment data using "chain-evm" and apply
  rules from "transaction-policy"; it cannot depend on "wallet-core".
- "chain-evm" may depend on "evm-simulation" for authority-free local execution
  values and a developer worker API. It owns the concrete RPC/proof adapter.
- "chain-evm" also owns public source/compiler acquisition and may consume opaque
  reproduced artifacts from "solidity-compilation". Source/runtime matching,
  bounded effect admission and workflow evidence remain in the chain owner.
- "solidity-compilation" owns fixed official compiler pins, bounded input/output,
  a separately signed Swift/JavaScriptCore helper and opaque compiler artifacts.
  It cannot depend on network clients, wallet, permissions, application storage,
  IPC, desktop or simulation crates. Its private native identity/resource FFI is
  the narrow unsafe-code exception documented in its README. The standalone GPL
  helper's complete source/build instructions/licence are packaged separately;
  GPL is not added to the Rust dependency allowlist.
- "evm-simulation" owns the fixed process protocol, pinned upstream execution
  adapters and one-shot isolated lifecycle. It cannot depend on wallet,
  filesystem grants, permissions, application storage, HTTP clients, desktop UI
  or concrete agent orchestration. Its narrow private native resource FFI is
  documented in its README; no model tool or signing route selects the worker.
- "worker-transport" owns only fixed-role packaged worker launch, kernel-bound
  native image identity, private pipe/control capabilities and actual child
  lifetime/resource enforcement. Its macOS XPC services launch strict workers
  and seal their own profiles before input. It cannot depend on source, EVM,
  wallet, application storage, network clients or desktop crates. Compiler/EVM
  codecs and evidence remain in their existing owners. There is no public raw
  path, PID, role-from-JSON or caller-supplied pin/profile/budget constructor.
  Packaged qualified paths cannot fall back to an uncontained process.
  The local Python PDF profile separately attests the signed service and
  keeps Python and Poppler in supervised processes with process creation
  disabled. App-core owns PDF skill identity, input review and artifact bytes.
- All other crates begin as independent leaves.
- "agent-core" defines model-neutral orchestration. It cannot depend on
  concrete filesystem, wallet, chain, x402, networking or audit
  implementations.
- "computation-runtime" owns the fixed sandbox protocol, embedded interpreter
  policy and one-shot child lifecycle. It cannot depend on project storage,
  filesystem capabilities, the desktop UI or concrete agent orchestration.
- "web-retrieval" owns canonical public HTTPS targets, validated DNS connection
  plans and the bounded static-response broker. It cannot depend on agent
  orchestration, the desktop UI, browser state, project storage, model runtime,
  computation, wallet or x402 code.
- "audio-runtime" is a portable leaf for microphone device callbacks, bounded
  buffering, sample normalisation and level measurements. It cannot depend on
  the desktop UI, application sessions, model inference or IPC schemas.
- "desktop-lifecycle" is a non-secret macOS notification leaf used by the
  native desktop wallet composition. It depends on native bindings and
  block ownership, never on wallet, IPC, model or application crates. Its private
  Objective-C bridge is the documented unsafe-code exception in its README.
- "wallet-core" owns vault and signing behaviour. It may consume the non-secret,
  lifetime-bound `ConsumedApproval` from "transaction-policy" so signing cannot
  bypass exact approval verification and durable single-use finalisation. It
  cannot depend on model, agent, filesystem, chain transport or x402 code.
- Frontend/Tauri code must not be added to any privileged crate.

Cross-boundary communication will use narrow value types and traits. A future
dependency that reverses one of these arrows requires an architecture review.

## Crate responsibilities

| Crate | Responsibility | Explicitly excludes |
| --- | --- | --- |
| "app-core" | Application composition and use-case coordination | Frontend rendering and secret handling |
| "app-storage" | Versioned SQLite persistence for settings, conversations, grants and non-secret metadata | Frontend database access and wallet secrets |
| "model-runtime" | Local inference lifecycle and normalised generation events | Agent policy, workspace access and wallets |
| "audio-runtime" | Portable, bounded microphone capture and 16 kHz mono normalisation | Desktop permission presentation and lifecycle, transcription and frontend IPC |
| "desktop-lifecycle" | Non-secret macOS sleep, screen/session and app deactivation notifications | Secrets, wallet policy, IPC, signing and model authority |
| "agent-core" | Model-neutral reasoning/tool state machine and ports | Concrete privileged implementations |
| "computation-runtime" | Fixed computation contract, private runner protocol and isolated interpreter lifecycle | Project path resolution, shell execution, networking and desktop orchestration |
| "web-retrieval" | Canonical public HTTPS target validation, DNS-to-connection binding and bounded static retrieval | Browser automation, ambient credentials, model policy, payments and desktop orchestration |
| "permissions" | Capability grants and authorisation decisions | Performing filesystem, network or signing effects |
| "filesystem-tools" | Handle-relative operations inside active grants | Wallet, inference and network access |
| "wallet-core" | Encrypted vault, key lifecycle and signing boundary | Broadcasting, RPC, agent and workspace access |
| "evm-simulation" | Bounded local Revm/Base worker, fixed protocol and isolated one-shot lifecycle | Wallet secrets, signing, submission, network IO, project grants and effect/source qualification |
| "solidity-compilation" | Exact compiler pins, isolated local compilation and opaque reproduced artifacts | Network acquisition, wallet, signing, simulation, approval and effect qualification |
| "worker-transport" | Fixed-role packaged native process, private byte pipes and trusted cleanup | Source/EVM codecs, wallet/signing, RPC, application data, raw caller-selected processes and qualification evidence |
| "chain-evm" | EVM types, construction, decoding and simulation interfaces | Private-key storage and UI approval |
| "transaction-policy" | Candidate binding, approval lifecycle and transaction rules | Key access and broadcasting |
| "x402-client" | Bounded x402 v2 HTTP protocol and payment construction | Direct signing and autonomous payment |
| "audit-log" | Separate bounded streams for content-free operational diagnostics and public transaction audit events, with explicit previewed exports | Arbitrary messages, telemetry, prompts, image bytes, signing payloads, signatures and secret-bearing diagnostics |
| "asset-store" | Bounded image validation, normalisation and private managed files | Source paths, URLs, model policy and database ownership |
| "ipc-types" | Rust-owned frontend-safe IPC schemas and validation limits | Secrets, capabilities and privileged implementations |

### `app-core` module layout

`app-core/src/lib.rs` is the thin composition facade: it declares the private
feature modules, retains the long-lived `AppCore` service container and startup
wiring, and re-exports the established crate API. Application behaviour is owned
by focused modules rather than accumulated in the facade:

- `execution_context/` owns host execution state and its model-visible projection;
- `chat_generation/` owns prompt admission, runtime generation and shared prompt
  conversion and scheduling support;
- `computation/` owns model-facing computation contracts, granted project-input
  binding and verified result preparation;
- `skills/` owns bounded package acquisition, review and immutable snapshot
  verification. The app-storage registry commits each snapshot with its metadata;
- `web/` owns permissioned search, retrieval authorisation, result preparation
  and managed remote-asset handoff;
- `workspace/` separates project/grant coordination from privileged filesystem
  operations, their audit records and operation concurrency;
- `dictation/` owns optional speech setup and subsequent session coordination;
- `models/`, `conversations/`, `diagnostics/` and `transaction_audit` own model
  lifecycle, conversation/asset lifecycle, bounded operational records and
  public transaction-audit coordination respectively;
- `evm_transactions/` separates durable nonce-owner lifetime, exact dispatch
  fencing, public monitoring and chat-turn admission;
- `working_context/` owns bounded persisted-history projection and semantic
  checkpoint reuse;
- `projection` owns IPC-safe value conversion and `error` owns the application
  error surface and source conversions; and
- `tests.rs` holds crate-facade and cross-module behaviour tests, while focused
  feature tests remain beside their owning modules.

These modules may add inherent `AppCore` implementations without changing the
public facade. New work belongs with the responsibility it changes; it must not be
added to `lib.rs` merely because the composition root can access every subsystem.

## Workspace policy

- The minimum supported Rust toolchain is 1.97. Zeta pins Rust 1.97.1 in
  `rust-toolchain.toml` for reproducible local and CI builds.
- Versions, edition, Rust version, licence and shared dependencies are declared
  in the root Cargo.toml.
- Crates inherit workspace lints and must declare internal dependencies through
  the workspace dependency table.
- Third-party dependencies must use compatible versions in the workspace
  table; wildcard versions and unreviewed Git sources are forbidden.
- "cargo deny check" is the dependency advisory, source and licence gate.
- Every crate is "publish = false" until a separate publication decision.
- Production unsafe code is denied by default. A future native bridge must be
  isolated in a reviewed crate with documented safety invariants.

### Password-vault ownership

`wallet-core/password_vault/` owns bounded credential/KDF ownership, the
version-2 encrypted wrapper, shared private Unix persistence and cancellable work
identity. `wallet-core/app_vault/` owns the version-3 shared app catalogue and
fresh signing capabilities. The normal desktop wallet controller composes these
with native secret input; no Keychain or Apple developer identity is needed.
The non-default `password-vault-prototype` desktop feature remains an isolated
regression harness. `src-tauri/src/password_wallet/` owns native
presentation and lifecycle composition in the matching non-default desktop
feature. The `app-core` feature only forwards this capability for its synthetic
integration test; it adds no secret storage or model-facing API. See [wallet security](../docs/security.md) for the normal format, trust model
and qualification limits. The v2 prototype
record remains historical evidence.

### Imported model file access

`app-core/models/external/` owns verified file registrations and their lifecycle.
`app-storage` persists optional opaque native bookmark bytes with each reference;
old path-only records remain readable. The desktop implements `ExternalModelAccess`
with read-only macOS bookmarks and RAII scope ownership. Portable crates do not
depend on Foundation or native UI. Availability and verified use restore access
before filesystem checks; grants never replace SHA verification. Removal and
replacement stop inference before releasing scopes, and scopes outlive provider
teardown. No bookmark, path or native scope is exposed through model/frontend IPC.

### Multipart chat model bundles

Catalogue schema v5 binds each split GGUF weight shard and required projector to
one conversion revision. The same release records the publisher revision,
reference encoder, tokenizer and patched runtime identities. The catalogue lists
weights in loader order, followed by companions. The app-core availability check
requires an import-verified or download-verified record for each required file and
checks its current access and file stamp. Existing schema v4 catalogue documents
and persisted single-file registrations remain readable with their original keys.

The multipart Settings flow is available when the Apple Silicon host has a
verified native Qwen4 worker and owns its inference service. Debug builds can
inspect file setup separately with `ZETA_DEV_QW4_SETUP=1`. The native commands select one explicit file at a time or
download the required missing members under a shared cancellation handle. The
download manager checks remaining disk bytes, verifies SHA-256 before publication
and retains partial data for retry. Each verified file is committed independently
in catalogue order. Import preserves its original location and read-only bookmark.
All four verified files are required for a selectable installation.

The host-only `AppCore::with_multipart_model_files` boundary restores registered
scopes and hands the strict loader its exact ordered weight paths and projector.
It holds the foreground lease until the loader callback returns. Paths and
bookmark data stay in the native host. Removal releases scopes and removes private
download files while retaining externally selected files.

### Native Qwen4 worker

The Apple Silicon source build stages a separate llama.cpp executable from the
Qwen4 runtime lock. Staging and signing require the worker protocol pinned by
that lock. The desktop authenticates the app seal and worker digest.
AppCore exposes this native profile through its own eligibility check, while
the generic llama.cpp and Ollama routes continue to reject multipart GGUFs.
An explicit per-chat switch commits after target startup admission, dropping
that chat's model-derived checkpoints only when the binding changes.

AppCore verifies a complete registered bundle on each pass. The worker receives
four read-only descriptors through an anonymous socketpair and loads them in
catalogue order without model path arguments. The channel reports prefill and
raw token pieces and requires an explicit native terminal. Chat encoding and
output classification live at the model adapter boundary.

One worker can stay resident between rounds for the same conversation, project,
context, and verified file revisions. Exact count-only admission uses this
worker without evaluating or changing the resident prompt. On generation, a
matching admitted prefix can restore a bounded in-memory recurrent checkpoint
and retain the corresponding attention and indexer state. Prefix comparison
includes image content identity and native positions. A miss reevaluates the
prompt. Active calls hold exclusive provider admission. Switching to another
cohort requires confirmed exit of the resident worker first. Catalogue reads
can inspect an existing Ollama provider or verify managed install metadata
without changing provider residency. Conversation deletion cancels active
work, retires any parked worker for that conversation, and prevents later
passes from acquiring its cache scope.

### Native Glimmer worker

The signed Apple Silicon release and Staging bundles admit the pinned Glimmer 1.5
release. Its worker runs the upstream inference engine in process. The host
gives it verified read-only descriptors over an anonymous socket, with no
worker listener. The exact worker admission counts text tokens and image
positions and enforces the remaining output budget. The host decodes complete
structured tool calls before they reach the existing tool admission path.
The first generation frame allows up to ten minutes for prefill. Each later
frame has a two-minute idle deadline. Both waits remain cancellable.
Skill instruction and resource budgets count framed text through the same
native worker before full prompt admission.

The catalogue requires the target and its projector. On the 32 GiB Staging
profile, installing the matching optional draft makes it eligible on the
next request. Native draft usage records proposed and accepted counts in
the opt-in diagnostics log.

Glimmer shares Qwen4's exclusive provider admission, verified worker
retirement and conversation deletion boundary. One live slot can stay
resident for the same project, conversation, worker, context and verified
target, projector and draft revisions. Count-only admission leaves evaluated
prompt state untouched. Generation may reuse the native token prefix when
the ordered digests of the image bytes match the previous pass. An image
change requests full prefill. Protocol 2 carries the explicit per-pass cache
decision. The native worker retains one live slot and keeps whole-prompt disk
and RAM caches disabled. The engine can fall back to full prefill when the
rendered prefix or a usable checkpoint is unavailable. Unscoped requests
retire their worker after use.

Inkling 2 Mini uses the same transport in signed Apple Silicon release and
Staging bundles. Its separate binding identifies the exact target, BF16
projector, worker, context and adapter. The worker admits exactly two
descriptors for this profile and uses the same embedded GGUF template and
image positions for count and generation. Both signed builds allow reuse
within the same conversation and verified binding. The ordered image digests
must match the previous pass, and the engine checks their rendered positions
as part of the shared prefix. The native stream must report cache usage within
the current admission, zero draft use, a recognised terminal reason, and
generation within the admitted output limit before the host accepts tool calls. Setup
verifies the upstream downloads or matching local imports. Inkling presents
one image per pass, prioritising an attachment in the latest user message.
Text-only follow-ups can retain the newest eligible image. The 32K context
allocation remains provisional.

### Speech model boundary

`model-runtime/catalogue/speech-v1.json` and `SpeechProfile` are an independently
versioned, ASR-only catalogue using the shared validated artefact identity.
`ModelCatalogue` remains chat-only. `model-runtime/asr/` owns compatible Whisper
artefact validation and a verified-use lease which excludes concurrent removal.
Its private speech storage reuses `ModelDownloadManager`; it introduces no chat
selection, microphone, platform audio or UI dependency. `app-core/dictation/`
coordinates installation, recoverable progress snapshots and one active dictation
session. Its session coordinator binds project, conversation, composer and draft
revision identity; owns ordered bounded events; and composes a verified speech-model
lease, portable capture and final-only recognition. Shared foreground admission
excludes dictation and chat generation without coupling their model lifecycles.
`ipc-types` exposes only bounded setup and session values. `audio-runtime` remains
an independent leaf: it exposes portable capture values and backend traits while
CPAL and platform stream types stay private. Desktop code owns permission copy,
bundle metadata, lifecycle cancellation and thin command adaptation.
