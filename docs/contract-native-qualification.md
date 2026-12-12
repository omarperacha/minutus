# Native contract review qualification

Packaged release builds offer contract workflows after verifying the compiler
and both execution workers. The release build runs `--qualify-contract-release`
against the signed bundle to check helper admission and the version 2 tool
schema. Use the signed debug Staging app for the diagnostics and native
interaction checks below.

## Display-only preview

Build the normal debug binary, then run:

```sh
cargo build -p zeta-desktop --locked
target/debug/zeta-desktop --contract-approval-preview
```

Append `--print` to emit the same complete review text without opening a window.
This mode returns before native application/UI setup and accepts no other input.
The fixed fixture illustrates a generic `store(42)` transaction. Its explicitly
labelled model-summary example is static fixture text, not model inference.

This early debug entry point creates only the native application and the actual
production approval renderer with a fixed synthetic display. It runs before
application setup and cannot open profiles, databases or vaults, contact RPC,
issue approval commitments, request a password, sign or send. All three choices
only close the fixture. Release builds reject the argument without starting the
application. Do not enter any wallet password: this preview never requests one.

Check the following on the actual screen, including a small window/screen size:

- The title and body clearly identify the synthetic fixture.
- Deny is the default keyboard action; Return must not approve.
- Approval requires explicitly choosing the separate approval button.
- The complete text is selectable and scrollable, including the end marker.
- Decision buttons stay visible outside the text pane.
- Exact network/account/target/function/arguments/value/fee/debit facts are legible.
- The model summary is at the top, clearly labelled untrusted with an adjacent
  warning that it is unverified and may be wrong. It cannot replace the exact
  host transaction facts and warnings immediately below it.
- Complete technical details remain available before the final `DISCLAIMER:`,
  whose first sentence warns that the model summary may be wrong.
- Approve, Deny and Dismiss each close only the fixture; no password or send follows.

The fixture checks rendering and native decision interaction. It does not
qualify an actual vault/password/signing workflow or prove a live transaction.

## Scripted stage-argument recovery

The normal signed debug staging package supports this fixed, read-only check:

```sh
"target/debug/bundle/macos/Minutus Staging.app/Contents/MacOS/zeta-desktop" \
  --qualify-stage-argument-recovery
```

The entry point runs before normal application setup and accepts no additional
arguments. It uses the real
packaged capability catalogue and production argument validator; missing packaged
workflow support fails the check rather than substituting a test schema.

The fixed trace fixture pairs `orchestration.complete_stage` with a workflow
containing the unsupported comparison `notEqual`. The production recovery hook
must produce two partial failed receipts, execute neither call, preserve the
original arguments, plan, revision and earlier fixed historical read receipt,
and charge the existing request/correction budgets. A separate preauthored
fixture uses `equal` and an expected value of `1`; this is an explicit scripted
alternative, never host normalisation or a model-generated repair. It must pass
ordinary argument validation and require explicit stage completion before the
plan admits the external-write stage.

The bounded JSON output labels this scripted scope. No profile, database, wallet,
Keychain, RPC, model, native prompt, source/effect qualification, signing or send
is accessed. A fixed historical read receipt tests retained bookkeeping;
its playback is neither a new observation nor proof of a current chain value.
This check establishes schema/recovery/plan routing only. Release binaries reject the flag before application setup.

## Post-submission observation and reconciliation

Use synthetic RPC fixtures to exercise pending receipts, eligible transient read
failures followed by confirmation, cancellation, aggregate deadline exhaustion,
malformed/hash/chain mismatch and reverted inclusion. Assert that observation has
no signer/send interface and retains the original hash; no second submission is
permitted. A null receipt is a normal pending response, while an absent result,
wrong ID or ambiguous result/error envelope still rejects.

Live workflow results keep submission acknowledgement separate from provider
receipt reports, canonical inclusion, recorded per-step completion and final
current goals. Verification-unavailable is a partial submitted result. Zero
verified completions does not mean zero transactions. A later unsigned getter
must remain a separate as-of-block observation without receipt or causation
credit.

The read-only `contract.reconcile_transaction` operation requires a retained hash
in the same chat and fresh outbound consent. It works from the durable journal
after restart without wallet unlock or fresh signing authentication. Test unknown
and cross-chat hashes rejecting before RPC, exact original signer/body/nonce/chain
binding, canonical inclusion success/revert, reorg/mismatch/cancellation, and
unchanged possible-send nonce ownership and attempt tombstones. Confirm that all
later unsent workflow steps remain retired. A receipt-only check cannot restore
a selected completion certificate or current goals, including when historical
completion records refer to different receipt blocks.

The captured Sepolia transaction
`0x543e7af2dce6b9aea0b81a40fa8decf08ab940e52d3f1a1a194127b93aed7d80`
is an offline regression for Amsterdam receipt accounting: receipt cumulative
gas is 138,041,977 while header gas used is 96,694,775. Check its exact signed
body, canonical header and both retained trie proofs through the production
receipt verifier. Exercise fork activation boundaries, historical single-counter
bounds, Amsterdam widened bounds and tampering rejection without network access.
Also test that candidate-body/proof rejection never reports verified inclusion,
while a later completion failure retains an actual opaque inclusion certificate
without completing the workflow. These fixtures do not grant signing authority
or replace live source/state completion qualification.

Debug-only `--qualify-contract-preparation --completion` diagnoses the retained
Sepolia transaction
`0x7080f780fc5bada96b17756bf702b191b8b62994afa606a6c37bfb2da4aa5b0c`
and current source-field condition `number == 42` without application/vault
startup, candidate construction, signing or submission. It reuses public
inclusion acquisition, reproduced source and the production post-inclusion
condition/final-anchor path under unchanged controls. It does not restore the
historical workflow's approved-body binding or completion certificate. Normal
release binaries reject the mode before native RPC settings are accessed.
Opt-in closed stage diagnostics distinguish failed proof operations and budget
exhaustion without provider prose, credentials, code, calldata or signatures.

The captured malformed workflow calls and the later confirmed execution plus
unavailable formal completion are separate regressions. Verify bounded multi-path
argument corrections without execution, and truthful deterministic reporting
when a cohesive contract task ends with a normal no-tool model final answer
before its last advisory bookkeeping stage is acknowledged. Neither correction
nor reporting can advance the plan, grant a write, or upgrade a getter into a
workflow completion proof.

## Initial native unlock

An existing selected locked account opens the same native unlock prompt used by
chat transfers and x402, while the user remains in chat. The host consumes the
user turn before prompting. Cancelling unlock must stop before outbound scope
review, RPC/source acquisition, transaction approval or signing. A fresh user
message is required for another attempt.

Successful initial unlock allows account-bound scope review and qualification.
It is not transaction approval or signing authentication. After exact native
approval, every write still requests a separate fresh signing password.

## Reporting the reached lifecycle

Distinguish initial unlock, outbound scope consent, exact transaction review and
fresh signing authentication. Scope consent precedes source/proof acquisition
and does not approve or sign a transaction. Report each boundary only from the
host's facts for that same workflow attempt and step; a dialogue from another
attempt cannot establish the current attempt's phase. An error code alone cannot
establish that a review was denied, a password was skipped, signing did not occur,
submission was impossible or source changed. Preserve an unknown result when
those facts are unavailable.

The native renderer uses a host-owned review kind. Outbound permission uses
“Allow data lookups” and describes disclosure consent; only the separate
transaction review uses “Approve exact transaction”. Both retain denial as the
default action. Generic workflow results include bounded, request-local lifecycle
observations even when initial source preflight fails. These observations carry
no signing authority and do not replace durable transaction reconciliation.

The compact `hostOutcomeSummary` is generated from those typed observations,
beside the full lifecycle. `latestObservedStage` identifies the latest recorded
boundary, rather than a diagnosed failure cause. Successful initial unlock must
remain distinct from a later signing-password failure. Password acceptance does
not establish successful authentication. Bounded native events distinguish a
presented password dialog, an actual Cancel-button decision, a host-aborted
dialog, invalidated work and the authentication result. Only those events may
establish the corresponding category; a generic `Cancelled` error cannot. A
credentials-rejected result does not establish a more specific password or vault
cause. Request-cancellation reasons are separately recorded when observed.

`currentWalletState: notObserved` prevents the initial locked/ready snapshot from
being reported as the current wallet state. These fields describe this invocation
only and cannot authorise a retry. Readiness or review requests do not by
themselves establish prompt visibility; native password presentation has its own
explicit event. The pre-write report budget includes up to eight native events
per step, all declared steps (up to sixteen), compact summaries and error-message
JSON quoting. The immutable declaration fixes that count before any write.

Fresh signing authentication succeeds before the post-authentication refresh;
the signer runs only after that refresh succeeds. A second refresh occurs after
a signature is returned and before submission admission. The same acquisition
error can therefore arise on either side of signing. Failure to return a
signature is also distinct from proof that no signing operation began. After
transport admission, retain any possible submission or known acknowledgement and
hash even when later state, receipt or completion proof acquisition fails.

Earlier reads report their original blocks. They do not prove a current value,
unchanged storage or unchanged source after a failed attempt. A zero count of
verified workflow completions does not mean no transaction was signed, submitted
or included. Stop the workflow and retain its durable attempt; error reporting
must not reopen an automatic retry or cleanup route.

## Read-only source diagnostic

Source-preflight clocks start inside the host operation, after model generation,
initial wallet readiness and outbound consent. The preceding Qwen turns do not
consume those deadlines. Each inspection and workflow currently creates a new
source provider, so a successful inspection does not skip the workflow's source
fetch and local compilation. Resident-model resource contention can still slow
the active compilation.

Keep these budgets distinct: source HTTP has a 5-second connection and 20-second
request limit; an artifact acquisition has a separate 90-second guard; the compiler
helper session has a 60-second wall limit, including launch, IO and reaping, and
independent CPU/memory limits. The `compilerExecution` diagnostic also includes
host input/output qualification, so its duration is not compiler CPU time. Source
qualification is descriptive and does not establish the later live execution
cohort. That cohort is selected after preparation begins, and another fresh
cohort is acquired after signing authentication. Model or human latency must not
be accommodated by extending an old evidence certificate.

`SourceQualificationFailed` carries a closed failure stage and reason, with
artifact-attempt and active-stage elapsed milliseconds. Source HTTP timeout is
reported only when the HTTP client establishes it. Compiler `Limit` is a resource
limit, not proof of a wall timeout. HTTP status and failure categories contain no
provider prose, endpoint credentials, source text or signed material. Bare
`SourceMismatch` errors without these details cannot establish which acquisition,
compiler or correspondence check failed. A later successful inspection does not
prove that an earlier failure was transient or grant a workflow retry.

The signed debug Staging executable can test the same source-inspection API
without starting the app profile or wallet:

```sh
MINUTUS_SOURCE_QUALIFICATION_DIAGNOSTICS=1 \
  "target/debug/bundle/macos/Minutus Staging.app/Contents/MacOS/zeta-desktop" \
  --qualify-generic-source ethereumSepolia \
  0x2738d13e81e30bc615766a0410e7cf199fd59a83 --repeat \
  > /tmp/minutus-source-inspection.jsonl 2> /tmp/minutus-source-inspection.log
```

This explicitly authorised diagnostic reads the configured RPC item through the
native settings owner; macOS may request Keychain access. It prints only the
public provider origin, never URL credentials, paths or query parameters.
It does not open a vault, request a wallet password, approve, sign or submit.
Release binaries reject this flag before native settings access.

`--repeat` makes exactly three independent source inspections in one process
after resolving the endpoint once. Each resolves `latest` afresh, verifies
header/account/storage/code correspondence and reproduces source with the
packaged compiler. The first and subsequent trials are separately labelled;
any source failure keeps the overall exit status unsuccessful. A final ordinary
runtime read is a labelled transport control and cannot qualify a failed source
trial. No automatic retry is added to production tools.

The optional diagnostic log contains only fixed stage/method/error categories,
without provider prose, request arguments, source text or response contents.
Source metadata remains a bounded unsigned observation with no write authority.

## Standard Ethereum Sepolia write fixture

Use the public `Storage` contract below for the single-write native gate. This
is a test fixture selection, not an admission allowlist or a source of signing
authority. Every run still needs ordinary source, proof, effect and refresh
qualification.

| Field | Standard value |
| --- | --- |
| Network | Ethereum Sepolia, chain ID `11155111` |
| Contract | `0x2738d13e81e30bc615766a0410e7cf199fd59a83` |
| Write | `store(uint256)`, selector `0x6057361d` |
| Arguments | One decimal integer `N`; start with `42`, or `43` if the proved current value is already `42` |
| Native value | `0` ETH; Sepolia ETH is needed for the transaction fee |
| Read-back | `retrieve()`, selector `0x2e64cec1` |
| Declared final field | `number` equals `N` |

[Sourcify's public API example](https://docs.sourcify.dev/docs/api/) identifies
this deployment. Its [complete original compiler input and source](https://sourcify.dev/server/v2/contract/11155111/0x2738d13e81e30bc615766a0410e7cf199fd59a83?fields=all)
contain one `uint256 number` in slot zero. `store` assigns its argument to that
field; `retrieve` returns it. There are no events, token approvals, modifiers,
external calls or proxy dispatch. The compiler is official
`0.8.7+commit.e28d00a7`, with optimisation explicitly disabled. This exercises
the restricted historical scalar tier, not the broader call-graph features.

On 11 November 2026, a fresh read-only RPC check returned chain ID `11155111`,
the same 336-byte runtime as the published source record, and `retrieve() == 1`.
Runtime SHA-256 was
`7db4de12f59f8a8230629b96ddcb7a9405dc0b5aaf5878bdf89cde697503bac6`.
These observations do not replace local reproduction or canonical proof checks.
The current default PublicNode endpoint rejects exact-header proofs with error
4444, `distance to target block exceeds maximum proof window`. A read-only
replacement-endpoint probe on the same date obtained account and four storage
proof responses from `https://sepolia.gateway.tenderly.co`, exact-hash code, the
correct chain ID and a matching canonical-header recheck. This establishes
transport availability for the exercised requests, not complete candidate or
human-gate qualification. See [Tenderly's public endpoint reference](https://docs.tenderly.co/node-rpc/rpc-reference).

In Staging, open **Settings → EVM RPC connections → Ethereum Sepolia → Set custom
URL**, enter that HTTPS URL in the native prompt, and choose **Save securely**.
Start a fresh chat request after changing the endpoint. Normal proof verification
and all admission/resource limits still apply; an in-flight request retains its
original endpoint. The debug `--qualify-generic-contract` command separately
hardcodes the default RPC and does not load this setting, so changing Settings
does not change that CLI command's result. Do not use it to judge the custom
endpoint. A different contract does not repair the default provider failure.

In the isolated `pnpm tauri:stage` profile, using the deliberately disposable
test wallet, run the same request separately for each decision path:

1. Read the current field and choose `N` so the intended successful write changes
   it. Ask chat to call `store(uint256)` with `["42"]` (or `["43"]` when chosen),
   zero native value, and require `number == N` after confirmation.
2. Deny or dismiss native transaction approval. The workflow must stop without
   requesting a signing password, signing or submitting. An initially locked
   wallet may already have requested its separate unlock password.
3. Start a fresh request, approve native review, then cancel authentication. The
   workflow must stop without signing or submitting.
4. Start another fresh request, verify the exact network, account, address,
   method, argument, field relation and fee bound, then approve and authenticate.
   Require exactly one submission and canonical inclusion with a successful
   receipt matching the signed transaction. Require fresh proved source-field
   completion and final-goal conditions `number == N` at a named block.
   Independently read `retrieve()` at the receipt block as a cross-check; this
   read alone is not proof authority and observes end-of-block state, including
   later transactions in the same block. Every attempt uses fresh qualification;
   fresh signing authentication occurs only after explicit approval. Never resume a
   cancelled approval.

Anyone can overwrite this globally shared cell. A subsequent value change is
not evidence that cancellation submitted, nor a lasting guarantee from a prior
write. A freshly proved field value unequal to `N` makes the current condition
unsatisfied. Missing proof or unresolved canonicality makes it unknown, not
successful. Preserve the receipt separately in either case. Any repeat starts a
new request with a distinct `N` and a new explicit approval; never automatically
repair or retry. Retain the Staging build, account, chosen argument, decision
path, transaction hash, receipt block and observed field as the human test
evidence. Do not record passwords or private keys.

## Read-only native preparation diagnostic

Before a wallet/UI write test, a debug Staging executable can exercise the same
native `Context::preflight` and `Context::prepare` methods against the configured
Ethereum Sepolia RPC:

```sh
MINUTUS_SOURCE_QUALIFICATION_DIAGNOSTICS=1 \
  "target/debug/bundle/macos/Minutus Staging.app/Contents/MacOS/zeta-desktop" \
  --qualify-contract-preparation --refresh --repeat
```

This fixed public fixture uses `Storage.store(uint256)` with `42`, zero native
value, and the public caller `0xdc61120438889f790111f72c8f9ca2054a0654d3`.
It proves no control of that caller. Its explicit prerequisite is `number == 1`;
predicted completion and final declarations require `number == 42`. If another
writer changes the shared cell, the prerequisite must fail rather than silently
changing the fixture. The caller must also satisfy ordinary proved execution
and fee validation.

The command resolves native RPC configuration once, emits only its public
origin, and creates a fresh disposable journal/user turn for each attempt.
To separate compiler-download availability from cached execution, append
`--cached-compiler /path/to/solc-emscripten-wasm32-v0.8.7+commit.e28d00a7.js`.
This debug fixture accepts only a bounded regular file matching that exact
official compiler checksum, before reading RPC settings, and copies it into its
temporary cache. It leaves the supplied file and the application's public cache
unchanged. Each trial still fetches source, proves current runtime and reproduces
it with the packaged attested helper. It introduces no alternate download origin,
DNS override, source/runtime fallback or signing authority.
`--repeat` requests exactly three independent preparation experiments;
`--refresh` additionally runs two real qualification refreshes and core
prerequisite revalidations, labelled post-authentication-equivalent and
pre-submission-equivalent. Those labels describe callback coverage: no native
approval, actual authentication, signature or signed validation is performed.
Every phase retains normal source/proof/cohort/resource admission. Any failed
attempt makes the command fail. Production chat receives no retry route.

Output is complete bounded public source/effect/cohort metadata, never raw
transaction payloads or credentials. The command invokes no wallet, review,
signing or send API, uses no real profile journal, and rejects release builds
before reading native RPC settings. It does not qualify model tool routing,
native consent/password interaction, transaction inclusion or a business goal.

## Remaining human gates

Review the source/effect/protocol/nonce/workflow evidence and exact supported
coverage before promoting this capability. Unknown source/proxy/function
families remain unsupported even after the human gate is closed.

Any actual native password/signing qualification needs a separately isolated
Staging identity/profile, explicitly synthetic test keys and a deliberate test
plan. Verify per-step fresh authentication and ordinary app switching after
approval/authentication: the exact authenticated attempt should continue in the
background. Separately verify that account changes, explicit wallet lock,
screen/session lock, sleep, cancellation and crash/restart revoke pending
authority. Retain partial allowance and uncertain-send display.
Do not use an ordinary profile or real vault as an implicit fixture. A live funded
or testnet submission, real keys, release or deployment requires separate explicit
authorisation. No automated/subagent result is an external security audit.
