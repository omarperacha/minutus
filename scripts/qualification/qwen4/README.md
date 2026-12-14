# QW4-001 native fixture probe

This standalone qualification build targets macOS arm64. It uses the
llama.cpp source archive for commit
`74e7f44650e264c311e777cd894e24f9847dc050` and the published first GGUF
shard of `ggml-org/Qwen4-35B-A3B-GGUF` at
`06c1bf24df22f0045948928730f4ac8169a81f30`. The first shard contains the
actual vocabulary and metadata. Its SHA-256 is validated by the runner.

The C++ renderer reads the original five chat fixtures. It tokenises
protocol and data spans independently and passes the admitted IDs to the
native prefill batch. The reference vectors were generated once with the
publisher’s encoder at `849378c8db0d4537b7c6731738147378729d8920`. This runner
consumes those pinned vectors as data. Python runs the fixture orchestration.

The worker and fixture probe build the same renderer from `scripts/qwen4`.
The adapter fixtures add Unicode trimming at assistant-history boundaries,
reference JSON number formatting, literal image marker spellings, and image
ordering when tool results are reordered. The publisher's encoder supplied
the full reference ID vectors, including image placeholders. Real image
prefill replaces the placeholders with projector chunks from the actual PNG.

The runner generates a small Llama model with synthetic weights and the same
vocabulary. It loads those weights through the real multipart loader with
memory mapping enabled and runs native prefill. Strict loading is opt-in and
treats the explicit ordered backbone list as authoritative. The Mach-O
`fopen` observer checks the attempted paths. The legacy decoy case checks that
the observer detects a real attempt opened through upstream discovery.

## Reproduce

From this directory, use the source archive pinned by the worker's
[runtime lock](../../../src-tauri/qwen4-runtime/runtime.lock.json) and the
pinned first shard. Use a fresh scratch directory for each reproduction.

```sh
qw4_archive=/path/to/llama-source.tar.gz
qw4_first_shard=/private/tmp/minutus-qw4-001/first.gguf
qw4_scratch="$(mktemp -d /private/tmp/minutus-qw4-probe.XXXXXXXX)"
printf '%s  %s\n' \
  d38efb6e46c90ab4d52e941702a9cee36b0c751b3eeb98aa54af6b04e4c82533 \
  "$qw4_archive" | shasum -a 256 -c -
mkdir "$qw4_scratch/source"
tar -xf "$qw4_archive" --strip-components 1 -C "$qw4_scratch/source"
git -C "$qw4_scratch/source" apply --whitespace=error "$PWD/strict-split-paths.patch"
cmake -S . -B "$qw4_scratch/build" -G Ninja \
  -DLLAMA_SOURCE_DIR="$qw4_scratch/source" -DCMAKE_BUILD_TYPE=Release \
  -DCMAKE_OSX_ARCHITECTURES=arm64 -DCMAKE_OSX_DEPLOYMENT_TARGET=13.3 \
  -DGGML_METAL=ON -DGGML_METAL_EMBED_LIBRARY=ON -DGGML_CCACHE=OFF
cmake --build "$qw4_scratch/build" --target qw4_fixture_probe qw4_file_audit
python3 run.py "$qw4_scratch/build/qw4_fixture_probe" \
  "$qw4_scratch/build/libqw4_file_audit.dylib" "$qw4_first_shard" "$qw4_scratch/results"
```

## Qualification boundary

The fixture suite covers the reference text prompts and ordered tool history
with synthetic tensors. The live target adds typed image parts and exercises
the real Qwen4 model. Wider JSON and Unicode serialisation and the other
reference history controls remain outside this fixture corpus. The loader
receives verified, canonicalised inputs. Path replacement across a packaged
app-to-worker launch remains a separate boundary to qualify.

## Live Apple Silicon qualification

Enable the isolated live target after applying the same pinned split patch.
It uses a single owned native worker, Metal, the matching projector and the
typed multimodal prompt API. The supervisor verifies every required artifact
before launch. Its silent-prefill test cancels the independent pipe read,
retires the native worker and checks its reap deadline. The transport under
test is the qualification process pipe.

```sh
cmake -S . -B "$qw4_scratch/build" -DQW4_BUILD_LIVE=ON
cmake --build "$qw4_scratch/build" --target qw4_live_probe
python3 run-live.py "$qw4_scratch/build/qw4_live_probe" "$qw4_scratch/live" \
  "$qw4_shard_one" "$qw4_shard_two" "$qw4_shard_three" "$qw4_projector" \
  --context 32768
```

The run writes native logs, ordered stream events and structured timings.
The first process starts after digest verification. The warm process measures
restart with the host filesystem cache in its naturally resulting state.
Native memory, disk and page-in counters are process-wide. The lazy tensor
messages identify the PLE mode.

The developer bookmark probe links the existing Minutus verifier and native
bookmark module. Compile `bookmark-live.rs` against the current workspace's
`model_runtime`, `serde_json`, `objc2` and `objc2_foundation` debug libraries.
Run `bookmark-live register STATE PIN_RECORD SHARD1 SHARD2 SHARD3 PROJECTOR`
and then `bookmark-live reopen STATE` in a fresh process. Redirect the
reopened paths to a JSON file and pass it using `run-live.py --reopened`.

`SandboxBookmarks.swift` is a separate AppKit qualification probe. Build it
into an ad-hoc signed app with App Sandbox, user-selected read-only and
app-scoped bookmark entitlements. Run `BookmarkStudy register` with the
external fixture paths and choose each named file in the native picker.
Run `BookmarkStudy reopen` with the same ordered paths in a fresh process.
The probe checks that a fresh process can read each file only while its
stored security scope is active.

For a signed live run, build the `qw4_live_embedded` target and place
`libqw4_live_embedded.dylib` in the qualification app's
`Contents/Frameworks` directory. Sign the library ad hoc before signing
the qualification app. Place the probe-owned managed member in its app
container. The live run used a temporary hard link to the same managed
inode. Pass `BookmarkStudy live CONTEXT MANAGED FIRST THIRD PROJECTOR`;
the three external members must appear in the order used by `register`.
The worker reads `text`, `red` and `blue` as newline-delimited fixture
requests from stdin. The signed host retains the scopes until native
inference finishes. Scope transfer into a separately packaged inference
worker remains a separate boundary.

## Live desktop tool qualification

The debug-only desktop evaluator uses the normal generation loop, tool
catalogue, workspace permissions and conversation persistence. It registers
the four local fixtures through the catalogue's SHA-256 verifier. The
synthetic inventory suite copies its workspace into an exclusive new run
directory. It downgrades that workspace to read-only before the final turn.
A second synthetic suite discovers a directory and reuses its issued path
reference after the permission downgrade.
The evaluator's additional tool restrictions keep network and native
approval actions outside this run.

From the Minutus checkout, run a debug desktop executable in a bundle layout
with its bundled resources and exact pinned native worker available. Use the
development setup gate and pass the four canonical local paths in catalogue
order. For a source development host, the existing `ZETA_DEV_QW4_WORKER` and
`ZETA_DEV_QW4_WORKER_SHA256` overrides can select the pinned development worker.

```sh
qw4_fixture="$PWD/scripts/qualification/qwen4/agent-fixture"
for qw4_case in suite references; do
  ZETA_DEV_QW4_SETUP=1 "$minutus_debug_executable" --qwen-efficiency-eval \
    "$qw4_fixture/$qw4_case.json" "$qw4_runs/$qw4_case" \
    "$qw4_shard_one" "$qw4_shard_two" "$qw4_shard_three" "$qw4_projector" || break
done
python3 "$qw4_fixture/verify.py" "$qw4_runs/suite" "$qw4_runs/references"
```

Use a fresh existing parent directory for `qw4_runs`. The verifier checks
the CSV against the image's known cells and the filesystem receipt. It also
checks that the read-only turn reports the permission boundary and that the
directory follow-up uses the reference from the first turn to obtain a fresh
broker listing.

### Prompt-prefix reuse

Protocol 6 requires the native worker's `--prefix-cache` mode. It supports
count-only chat preparation with request opcode 5 and reports restored
positions and tokens in prefill frame 10. Count-only preparation returns the
ordinary admission or rejection frame and preserves the cached sequence. A
new worker starts cold.

Compare the same structured inputs with and without `--prefix-cache`. Check an
exact repeat, a suffix change, and a different image at the same position.
Confirm the cold and warm outputs and termination reason, then disconnect during
prefill and verify exit. In desktop fixtures, inspect content-free
`execution_round_completed` records for `providerCachedPromptTokens` and
`promptEvaluationMs` alongside the verified tool outcomes. The worker reports
zero cached tokens when a prompt has no eligible checkpoint.
