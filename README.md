![Minutus — Your local AI workspace.](docs/media/minutus-banner.png)

# Minutus

Minutus is a local AI desktop application for Apple Silicon macOS. It combines
local chat and image understanding, optional dictation, permissioned workspace
tools, web retrieval, and an optional EVM wallet with trusted native approvals.

Chat inference and speech recognition run on your Mac. Network features have
separate purposes and boundaries; see [privacy](docs/privacy.md). Model weights
can be downloaded in-app or imported from local files. They are not included
in this repository or app bundle.

## A quick look

![A sample chat in Minutus: type a question, send it, and read the response.](docs/media/minutus-chat.gif)

*UI demonstration with a scripted sample response; timing is illustrative.
[View the still image](docs/media/minutus-chat.png).*

## Run from source (release build)

Minutus is in beta. The instructions below build an optimised app from your
checkout. See [release and distribution details](docs/releases.md).

Requires Apple Silicon macOS 13.3+, Xcode command-line tools, CMake 3.24+,
Python 3.12+, Node.js 22.23.4, pnpm 10.2.0, and Rust via rustup. The Rust toolchain and
package dependencies are pinned in this repository.

From the repository root, build and open the optimised application:

```sh
# First-time toolchain setup with nvm:
nvm install
nvm use
npm install --global pnpm@10.2.0

# Install locked dependencies, bootstrap, check and build:
./scripts/setup-release.sh
open target/aarch64-apple-darwin/release/bundle/macos/Minutus.app
```

On subsequent builds, run the script and then `open`. The script selects the
pinned Node version with nvm when available, checks prerequisites and stops on
the first failure. It does not launch the app or install system prerequisites.

Bootstrap downloads hash-verified runtime sources and archives, then builds
the Qwen4 inference worker, tokeniser, speech helper and computation service.
Download or import the model weights separately in the app.

The local app is signed ad hoc and works without an Apple developer account or
certificate, including its wallet. Official distribution signing and notarisation
are separate. See [build instructions](docs/build.md) for troubleshooting and
[privacy](docs/privacy.md) for local storage and logging.

## Capabilities

| Use case | What Minutus currently supports |
| --- | --- |
| Chat and reasoning | Local text conversations, streamed replies, project chat history, and Quick/Balanced/Deep effort controls. |
| Image understanding | Questions about static PNG, JPEG and WebP images, including images in a granted workspace. Vision requires the model’s matching projector. Image limits depend on the selected model. |
| Workspace assistance | Find, search and read granted files; create folders and edit text, code, CSV and TSV with write permission. File edits have diffs and explicit undo. Credential and execution-control paths are protected. |
| Computation and data tasks | Bounded JavaScript computation in an isolated native service, including calculations over explicitly bound project inputs. It has no general shell, Python environment or ambient filesystem/network access. |
| Web research (search requires configuration) | Brave Search with a configured API key, and bounded public HTTPS retrieval. Native approval shows the search query or full retrieval URL. This is retrieval, not interactive browser automation. |
| Dictation | Local microphone transcription into an editable message draft using a separately installed Whisper model. You review and send the message yourself. |
| Optional EVM wallet | Create, import and recover accounts, view ETH and native USDC balances, and track transactions submitted through Minutus. [Wallet setup](docs/usage.md#wallet). |
| ETH and USDC transfers | Send ETH or native USDC from Wallet or chat on Base mainnet, Ethereum mainnet, Base Sepolia and Ethereum Sepolia. Each transfer requires native review and fresh app-password authentication. Chat requires an explicit network, hexadecimal recipient and exact amount. |
| Read-only contract inspection | Chat can inspect deployed contract code and make bounded typed reads on those four networks. Each operation is available without a wallet and requires native outbound approval. [Supported reads and source inspection](docs/contract-observations.md). |
| Arbitrary contract execution | Chat can request individual EVM contract writes and multi-step workflows. Minutus reproduces the ABI from published Solidity source, checks the deployed code and qualifies the requested execution effects. Each write requires native approval and fresh app-password authentication. The packaged app verifies its compiler and execution helpers before offering this feature. [Supported contract workflows](docs/generic-contract-qualification.md). |
| Paid x402 resources | With a wallet, chat can make x402 v2 exact USDC payments to supported public HTTPS services on Base mainnet. Bodyless GET and supported Bazaar JSON POST purchases require separate native request and payment approvals. [Supported services and limits](docs/x402.md). |

See [Wallet and chat capabilities](docs/usage.md#evm-capabilities-by-entry-point).

Web search/retrieval, model downloads and wallet RPC contact external services.
Local chat and dictation need no cloud inference account. See
[privacy](docs/privacy.md) and [security](docs/security.md) for the boundaries.

## First run

1. Choose a model on the setup screen and download it, or choose **Import local
   files** if you have the exact supported weights. Every required module must
   be verified before setup completes; optional modules can be added later.
2. Create a project, then start a chat. Folder access is optional.
3. To work with files, add a specific project folder in project settings. Access
   starts read-only; enable **Read and write** in **Project settings > Folder
   access** before requesting file creation or edits.
4. For web search, add your Brave Search API key in **Minutus settings**. Dictation
   needs its separate speech model; the wallet is optional too.

See [using Minutus](docs/usage.md) for model import, folder permissions, wallet
recovery and common problems.

## Model compatibility

The bundled catalogue supports these profiles. Download sizes include all declared
companions; memory recommendations are starting points, not measured requirements
for every task or context size. Weights are installed separately from the app.

| Model/profile | Status | Supported role | Required files / recommended unified memory |
| --- | --- | --- | --- |
| **Qwen4 35B-A3B · GGUF (Q4_K_M)** | Recommended on Apple Silicon | Streaming text, separate reasoning, one static image per message and native structured tools | 31.21 GiB for three shards and the required Q8_0 projector. Use 32 GiB unified memory as the starting recommendation. |
| **Qwen3.8 27B · GGUF (Q4_K_M + MTP)** | Recommended where the native Qwen4 runtime is unavailable | Text, reasoning, image understanding and native tool calls for workspace, computation and web workflows | About 16.5 GiB complete bundle; 30 GiB memory recommended |
| **Muse Glimmer 1.5 30B · INT4 GGUF** | Signed Apple Silicon builds | Text, reasoning, image understanding and structured tool calls | About 16.16 GiB for the target and required projector, plus 1.75 GiB for the optional draft. Real-weight inference was qualified in signed Staging on a 32 GiB M1 Pro. |
| **Inkling 2 Mini · IQ4_NL GGUF** | Local import on signed Apple Silicon builds | Text, reasoning, static image input and structured tool calls | 17.02 GiB for the weights and required BF16 projector. The 32K context allocation is provisional. |
| **Whisper large-v3-turbo Q5_0** | Separate optional dictation model | Speech-to-text input for chat | About 547 MiB; installed independently |

Chat profiles default to a 32,768-token context. The Glimmer 1.5
profile supports up to 32,768 context tokens and 4,096 output tokens per round.
Qwen3.8 supports up to 262,144 context tokens and 8,192 output tokens. Qwen4 defaults to
8,192 tokens at 32k and above, and 4,096 tokens at 16k.
Text, reasoning and tool calls share that allowance.

### Qwen4 setup and context

Qwen4 runs locally using the bundled llama.cpp Metal worker. Setup requires
three Q4_K_M weight shards and the matching Q8_0 vision projector. Qwen4 draft
acceleration is deferred. [Pinned GGUF bundle](https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF/tree/06c1bf24df22f0045948928730f4ac8169a81f30) ·
[Required files and setup](docs/usage.md#qwen4-on-apple-silicon).

In the chat composer, **Capacity** offers **Small · 16k**, **Default · 32k**,
**Large · 64k**, **Extra large · 128k**, **Super · 256k**, **Ultra · 512k** and
**Max · 1M**. The selected window includes the prompt and reserved output.
Longer prompts need more memory and take longer to process.

At 32k and above, the per-round output ceiling is 8,192 tokens. Reasoning
allowances retain their previous baseline. A round with a bulk tool can use the
full ceiling at Balanced or Deep. Quick bulk-tool rounds use up to 4,096
tokens. If an eligible Qwen4 answer reaches its limit,
Minutus can use one extra answer-only pass of up to 4,096 tokens. This pass
continues any partial reply with thinking and tools disabled.

An M1 Pro with 32 GiB unified memory and macOS 26.7.3 completed near-limit
synthetic prompts at 64k and 128k. The 256k, 512k and 1M settings passed
boundary admission and short generation. Tests allocating those full windows
hit Metal memory limits on that Mac.

### Importing local weights

Already have the weights? **Import from local files** verifies the exact catalogue
revision and quantisation and uses the files in place. It never copies, moves or
deletes external weights. SHA-256 is checked on import and when locating files
again. Qwen4 also checks the identity and change time of each opened file.
On first use, older Qwen4 registrations acquire that receipt through a fresh
verification. If files move, expand the import controls in Settings and use
**Locate local files**.
See [model setup and troubleshooting](docs/usage.md#models).

This is not a general loader for arbitrary GGUFs, Safetensors files or Ollama
tags. Other chat models and cloud inference providers are not integrated. The experimental
MLX profile is hidden and disabled in release builds. Image/video/audio
generation, spoken responses and live voice/video conversations are not current
app capabilities; image understanding and dictation are separate input features.

## Accelerated Qwen3.8

Minutus bundles [Accelerated Qwen](https://github.com/omarperacha/accelerated-qwen-3.8),
a Metal-optimised local inference backend for the supported Qwen3.8 27B configuration
on Apple Silicon. It optimises token generation and internal model-state handling
while using the same model weights and image projector. It runs on your Mac,
and Minutus manages it alongside the standard runtime, so no separate Ollama
installation is needed. Automatic acceleration is currently enabled for the measured 10-core M1 Pro with
32 GiB unified memory. The measured tuning uses the pinned model/runtime, a 32k
context and one managed slot. Other Macs use the standard backend. Larger context
windows use manifest settings rather than the measured tuning. The model listing
alone does not promise acceleration or the same performance on every Mac.

## Qwen agent behaviour

Minutus follows Qwen's structured assistant/tool conversation pattern, with
separate thinking, visible content and tool-call channels. In Qwen4, Quick,
Balanced and Deep map to low, high and extra-high reasoning effort. In Qwen3.8,
Quick disables thinking, and Balanced and Deep use medium and high effort.
Minutus applies its own context limits, tool controller, permissions and
payment approvals. [Qwen-Agent technical comparison](docs/qwen-agent-alignment.md).

## Development

Packaged staging uses **Minutus Staging.app** and a separate data profile from
release builds. For frontend hot reload and Rust debug builds, use the development runner after
installing dependencies and bootstrapping the native inputs above.

**Debug builds retain sensitive local traces.** `tauri:dev` and the default
`tauri:stage` build record raw tool arguments/results, which can contain workspace
text, paths and URLs. The ordinary logging preference does not disable these
traces. Use synthetic data and keep traces out of public reports. Release builds
omit this tracing; see [logging details](docs/privacy.md#models-and-diagnostics).

```sh
pnpm tauri:dev
```

Public HTTPS x402 purchases are available in release builds. The separate
localhost/Base Sepolia qualification transport remains debug-only and requires
an explicitly configured scope. See [x402 support](docs/x402.md).

## Contact

Minutus is sponsored by [FlowZed](https://flowzed.com/?ref=github).
For questions or support, email [hello@minutus.ai](mailto:hello@minutus.ai).
For vulnerability reports, follow [SECURITY.md](SECURITY.md).

## Licence

Original Minutus code is Apache-2.0. Fonts, bundled runtimes and model weights
have their own licences; see [third-party notices](THIRD_PARTY_NOTICES.md).
The accelerated Qwen dependency is pinned from
[accelerated-qwen-3.8](https://github.com/omarperacha/accelerated-qwen-3.8).
