# Using Minutus

## Models

On first launch, choose a chat model and download its bundle or import matching
local files. Installed models and the default for new projects/chats are managed in **Minutus settings**.
Projects can select a different installed model in their own settings.
The [README compatibility table](../README.md#model-compatibility) lists sizes,
capabilities and memory recommendations. Larger contexts need more memory.

Choose **Import local files** to expand the module list. Every module is labelled
**Required** or **Optional**, including after it is ready. Each module has its own
**Import** action and offers **Download** when Minutus supports downloads for that
model. The file picker names the specific module and its full expected filename.
Choosing a file starts its SHA-256 verification immediately. Cancelling the picker leaves all previously verified modules intact.
A similarly named file or different quantisation is not enough.

You can mix sources: import the main weights and download just the missing
projector, for example. The module list shows **Imported · Verified** or
**Downloaded · Verified** after each successful operation. Verification of a
large local file can take time without a download.

Qwen3.8 and Glimmer 1.5 require their main GGUF and matching image projector.
On signed Apple Silicon builds, Glimmer 1.5 setup downloads missing required
modules and retains already verified files. You can also import the official
INT4 target and matching projector individually. Allow about 16.16 GiB for
the required files. Add the optional 1.75 GiB DFlash-2 draft in Settings under
**Manage modules**. The verified draft activates automatically with at
least 32 GiB of unified memory. Real-weight testing ran in signed Staging
on an M1 Pro with 32 GiB.

Glimmer supports a 32,768-token context, up to 4,096 output tokens per round,
and up to four static images in a prompt, within the context and attachment
limits. It runs offline after its required files have been verified.
See the [pinned model files](https://huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF/tree/916bf4e6737f6e99751310a7d4c569f21da516aa),
[licence](https://huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF/blob/916bf4e6737f6e99751310a7d4c569f21da516aa/LICENSE)
and [usage policy](https://huggingface.co/meta-models/Muse-Glimmer-1.5-30B-GGUF/blob/916bf4e6737f6e99751310a7d4c569f21da516aa/USAGE_POLICY.md).

On signed Apple Silicon builds, choose **Download** for Inkling 2 Mini or
import `Inkling-2-Mini-IQ4_NL.gguf` and `mmproj-Inkling-2-Mini-BF16.gguf`.
The required files total 17.02 GiB. After both files are verified, choose
Inkling in the composer. A new attachment becomes the image Inkling sees.
A text follow-up can refer to the latest eligible image. The 32K context
allocation is provisional.

Muse Glimmer 1.0 has been retired. Existing chats stay readable. A chat using
1.0 moves to 1.5 when the replacement is ready and shows an in-chat notice.
You can open Settings to set up 1.5 or choose another available model.

External files remain yours: Minutus does not copy, move or delete them.
**Remove from Minutus** in Settings forgets their registration and app-owned runtime references.
Removing a downloaded, app-managed model is a separate operation that can delete
those managed weights.

| What you see | What to do |
| --- | --- |
| Not installed | Download the model or import the matching local files. |
| Setup incomplete | Import or download each missing **Required** module. Already verified modules are retained. |
| Unavailable | Reconnect its drive or restore access, then use **Locate local files** in the expanded import controls to verify the files at their current locations. |
| Verification failed | Supply unchanged catalogue files; renaming an incompatible file will not make it valid. |
| Download paused/failed | Retry to resume retained partial data. A cancelled download does not register an incomplete model. |

On macOS, new imports retain read-only file access across app launches. If you
imported with an older build that stored only a path, use **Import local files**,
then **Locate local files** for each unavailable module once. Verification saves
the persistent access grant without copying or moving the weights. Files on a
disconnected drive, or access revoked by macOS, can still require locating again.

### Qwen4 on Apple Silicon

Minutus uses [`Qwen/Qwen4-35B-A3B`](https://huggingface.co/Qwen/Qwen4-35B-A3B/tree/849378c8db0d4537b7c6731738147378729d8920)
through the pinned [`ggml-org/Qwen4-35B-A3B-GGUF`](https://huggingface.co/ggml-org/Qwen4-35B-A3B-GGUF/tree/06c1bf24df22f0045948928730f4ac8169a81f30)
Apache-2.0 conversion. The complete bundle is 33,512,032,704 bytes (31.21 GiB)
of download and installed model data. All four files are required for setup.

- `Qwen4-35B-A3B-Q4_K_M-00001-of-00003.gguf`
- `Qwen4-35B-A3B-Q4_K_M-00002-of-00003.gguf`
- `Qwen4-35B-A3B-Q4_K_M-00003-of-00003.gguf`
- `mmproj-Qwen4-35B-A3B-Q8_0.gguf`

Use 32 GiB of unified memory as a starting recommendation for this profile.
Streaming text, reasoning, structured tools and static image input were tested
with Metal on an M1 Pro with 32 GiB of unified memory and macOS 26.7.3. Qwen4
defaults to 32k and offers 16k, 64k, 128k, 256k, 512k and 1M in the chat capacity
selector. The worker sizes its native cache to the admitted prompt and response
allowance. Near-limit prompts can require substantially more memory than the
32 GiB starting recommendation. Qwen4 allows one image per message and defaults
to an 8,192-token output ceiling per model round at 32k and above, with the
previous standard reasoning allowances retained. At 16k, the ceiling remains
4,096 tokens. There is no separate output-limit selector. Effort can set a
lower allowance for a round. Quick rounds with tools that carry a whole file or
table use up to 4,096 tokens. Reasoning, answers and tool calls share the
round's allowance, which is reserved from the selected context.
When Qwen4 reaches its limit while answering, Minutus can use one additional
4,096-token pass to finish the reply. This pass uses the same model and selected
context, with thinking and tools disabled. Outstanding tool work stays on the
ordinary recovery path.
Audio and video input are outside the Qwen4 profile. Qwen4 draft acceleration is
deferred, so the setup list contains the four ordinary generation files.

## Projects and files

Create a project to group related chats. Chat works without granting a folder.
Add a folder in project settings when you want file tools. Choose a specific
project directory: home, Library or another folder containing Minutus's private
application data is rejected. Credential and execution-control paths are also
protected, even inside an otherwise granted folder.

New grants are read-only. Enabling read and write permits ordinary edits without
a confirmation for each one. Review the diffs and use undo when needed. A writable
folder may contain runnable code; review changes before executing it elsewhere.
After changing folder permissions, you can retry in the same chat. Minutus can
reuse previously discovered file references, subject to current access checks.
See [security](security.md) for the exact boundary.

## Skills

Open **Skills** in the sidebar and select **Import Folder** for a local
Agent Skills folder containing `SKILL.md`. Choose **Add from GitHub** to
paste a public repository link and select a skill, or use a link to the skill
folder or its `SKILL.md`. In chat, send something like
`add this skill https://github.com/anthropics/skills` to open the same review.

Review the instructions, source and any declared requirements before installing.
Minutus saves a private snapshot. The Skills tab can inspect, disable, replace
and remove that copy. Replacement preserves your availability settings.

Describe the task you want done. Minutus offers eligible installed skills to
the model, which can select a suitable one and read its bundled text references
and templates as needed. To name a particular skill, start the message with
“Use the release-summary skill to summarise these notes.” **Only when named in
chat** reserves a skill for this form of request.
The activity timeline shows which skill was loaded and whether you named it
or Minutus chose it. Activation applies to the current response.

## Optional features

- **Web search:** save a Brave Search API key in **Minutus settings**. Queries go
  directly to Brave after native approval; opening a result needs separate URL
  approval. A browser account or a wallet is not needed for local chat.
- **Dictation:** download the separate speech model in settings, then use the
  composer microphone and grant macOS microphone permission. Transcription stays
  local. Dictation and chat generation share one foreground slot.
- **Appearance:** Light is the default. Choose Light, Dark or System in settings;
  the choice is saved for the next launch.

## Wallet

The optional wallet works in source builds without Apple developer credentials.
Its app password must be at least 15 characters. Each newly generated account has
its own 24-word recovery phrase; an imported private key needs its own backup.
One account's phrase does not recover other independent accounts.

Unlock to verify accounts and display receiving addresses. Native password and
approval windows handle secrets and signing. Keep phrases and keys offline;
never paste them into chat, an issue or an email.

If you forget the app password, the locked wallet's security settings offer
recovery by phrase or private key. **This replaces the entire app vault with one
recovered account.** Other accounts require their own backups. Removing an account
or deleting the vault does not recover it or securely erase backups. There is no
silent migration from older wallet storage. See [security](security.md#wallet-recovery-and-transaction-approvals).

### EVM capabilities by entry point

| Capability | Wallet screen | Chat |
| --- | --- | --- |
| ETH and native USDC transfers on Base and Ethereum mainnet | Available, with native review and fresh password authentication | Available through `wallet.request_transfer`, with the same native controls |
| ETH and native USDC transfers on Base Sepolia and Ethereum Sepolia | Available for testing, with the same approval requirements | Available through `wallet.request_transfer`, with the same native controls |
| x402 exact USDC payments on Base mainnet | Initiated through chat | Available for supported public HTTPS services; separate request and payment approval |
| Bounded unsigned contract reads/runtime metadata | Not available | Available with separate native outbound approval; reads require a semantic plan |
| Source-qualified contract writes and declared workflows | Not available | `contract.request_workflow` is available in the packaged app when the compiler and execution helpers pass admission. Version 2 requires independently reproduced source and complete structural effects, separate native review and a fresh password for each write. |
| Unknown source/proxy writes, swaps and bridges | Not available | Not available |
| Arbitrary typed-data or message signing | Not available | Not available |

Choose the network explicitly, whether using Wallet or chat. For example:
“Send 0.001 ETH on Base Sepolia to 0x1111111111111111111111111111111111111111.”
Chat transfers accept only ETH or native USDC, exact positive amounts and hexadecimal
recipients. ETH-to-contract transfers remain available through Wallet's existing
explicit warned review; chat transfers require a code-free recipient. ENS and “send all” remain unavailable. Start a contract workflow with an existing selected account. If locked, it prompts native unlock while you remain in chat, before outbound scope consent. Cancelling unlock stops that attempt; another attempt needs a fresh user message. Initial unlock does not approve a transaction: every write still needs exact native approval and a separate fresh signing password, and later lock/account changes retain normal readiness and epoch checks. Other contract writes use only the separately advertised [declared workflow](generic-contract-qualification.md). Version2 freezes exact ABI functions, arguments, native values, historical dependencies, fresh prerequisites and final goals. All source/ABI and condition shapes are admitted before the first write; missing or unsupported source/compiler/layout/dispatch/effect evidence rejects. Source field names and logs do not establish economic semantics. The [earlier bundled token profile](contract-qualification.md) remains compatible. A successful earlier approval may leave allowance when a later step stops; there is no automatic cleanup or retry. [Unsigned contract observations](contract-observations.md) use a separate read-only path without wallet unlock. Minutus resolves the sender from the activated wallet and
uses the same native review and fresh password signing path as Wallet. Read the
network, sender, recipient, amount, signed execution cap and fee budget in that native window.

Denial, cancellation, expiry or a preparation failure ends that turn's attempt.
A deliberate retry requires a new user message and fresh review. A submitted
transaction is pending, not confirmed. If submission is uncertain, check its
known hash in Wallet before sending again. Proven-unsent work can be retired
safely. If an earlier transaction remains uncertain, a new chat transfer request
opens a separate native uncertainty review. Keep blocked is the default. Choosing
to allow new requests acknowledges the risk of additional payments; it neither
retries nor cancels the earlier transfer, and every new transfer still requires
its own exact native approval and fresh password. Monitoring history is retained.
The preparation screen shows an initial fee quote. Native review shows the fee
budget before you approve, including 50% headroom on Base L1/operator estimates.
That budget stays fixed during the attempt. Base's extra fees can change before
inclusion; they are separate from the execution fee cap in the signed transaction.
ETH pays network fees; USDC transfers require ETH as well as USDC. Changing chain
facts can invalidate approval and require a newly prepared transaction.

The transaction/authorisation decoder does not grant general signing or contract
execution. The separate local x402 qualification tool remains debug-only and
Base Sepolia-only; ordinary reviewed chat transfers support all four networks.

## Paid x402 resources

With an optional wallet, Minutus can use supported public HTTPS x402 services
with USDC on Base mainnet. Review the destination and any request body before
they leave your Mac, then separately review the exact payment and authenticate
with the app password. Discovery alone never authorises spending. If a payment
outcome is uncertain, check the existing receipt or merchant order rather than
asking Minutus to repeat the purchase. See [supported services and limits](x402.md).

## Help and bug reports

If native helpers are missing during a source build, rerun bootstrap as described
in [build troubleshooting](build.md#run-the-release-build). An unavailable model
is handled separately using the table above.

For a bug report, include the source commit or app version, macOS version, Mac
chip and unified memory, model/profile, steps to reproduce and a redacted error.
Use synthetic inputs where possible. Keep raw traces, workspace content and
wallet material private. Contact [hello@minutus.ai](mailto:hello@minutus.ai);
report vulnerabilities privately through [SECURITY.md](../SECURITY.md).
