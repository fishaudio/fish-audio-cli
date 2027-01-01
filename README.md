# Fish Audio CLI

Generate speech, transcribe recordings, and manage Voice Agents from your terminal.
Use `fa` or `fishaudio` for the same commands.

[Quickstart](https://docs.fish.audio/cli/quickstart) · [Command reference](https://docs.fish.audio/cli/reference) · [Troubleshooting](https://docs.fish.audio/cli/troubleshooting)

<a id="install-precompiled-binaries"></a>

## Install

Choose one installation method. The official scripts download the latest stable
[release](https://github.com/fishaudio/fish-audio-cli/releases/latest) and verify the binary archive's SHA-256 checksum.
Fresh, unpinned installs from the official scripts enable [update notices](#update).
Run `fa update policy off` to disable them. Updates install only when you request them.

### macOS and Linux

```sh
curl -fsSL https://fish.audio/install.sh | sh
```

If your shell can't find `fa`, add `export PATH="$HOME/.local/bin:$PATH"` to your
shell profile and open a new terminal. Linux and WSL require glibc 2.34 or later
on x86-64 and 2.39 or later on ARM64.

### Windows x64

Run this in PowerShell 5.1 or later, then open a new terminal.

```powershell
& ([scriptblock]::Create((irm https://fish.audio/install.ps1)))
```

### Homebrew

On macOS or Linux, use the [Fish Audio tap](https://github.com/fishaudio/homebrew-tap).

```sh
brew install fishaudio/tap/fishaudio
```

### APT

On Debian or Ubuntu, [add the signed repository](https://docs.fish.audio/cli/installation#apt)
once. After that, install the package with APT.

```sh
sudo apt install fishaudio
```

See the [installation guide](https://docs.fish.audio/cli/installation) for custom
paths and uninstall instructions. To build from source, see [Contributing](CONTRIBUTING.md#install-from-a-checkout).

<a id="download-with-a-github-account"></a>
<a id="install-with-github-cli"></a>

For authenticated downloads or a release mirror, see [alternative installers](CONTRIBUTING.md#alternative-installers).

## Generate your first MP3

Sign in through your browser and choose a team. Check that the team and
available API credit are correct before synthesizing speech.

```sh
fa --version
fa auth login
fa team current
fa billing balance
```

Synthesis uses that team's API credit. Run this in a directory without an
existing `hello.mp3`. The CLI refuses to overwrite a file.

```sh
fa tts "Hello from Fish Audio." --model s3-pro -o hello.mp3
```

Replay the saved file offline at no charge. On Linux, install `ffplay` or `mpv`
for playback.

```sh
fa play hello.mp3
```

For a live preview, omit `-o`. To play and save in a single request, add
`--play` alongside `-o`. [Learn about streaming and subtitles](https://docs.fish.audio/cli/tts).

## Compare two recordings offline

With two local MP3 or WAV files, run this in an interactive terminal.
Playback starts with A. Neither file is uploaded or changed.

```sh
fa play a.wav --compare b.wav
```

Press **A** or **B** to play either take from the start, **Space** to stop
or replay, **Enter** to print your choice, or **Esc** to exit. Comparison
requires a terminal and does not support `--json`.

If you hear nothing, run `fa doctor audio` for a silent check or
`fa doctor audio --play` to play a short test chime. Both work offline.

The free models `s3-pro-free` and `s2.1-pro-free` require speed 1 and volume
0 dB. Leave both options out to use those defaults. Other values fail
locally with `invalid_input` before synthesis.

## Choose a model and a voice

A **model** is the engine (`--model s3-pro`). A **voice** is the speaker
(`--voice VOICE_ID`). List speech engines or inspect one without signing in.

```sh
fa models
fa models get s3-pro --json
fa tts models
fa asr models
```

For scripts, select an entry in `fa models --json` by `task` and, for ASR,
`mode` (`file` or `live`). Prefer `is_default` for each task and mode. Check
`supported_by_cli` and `deprecated` before choosing another engine.
The CLI adds realtime engines missing
from the public catalog and marks them with `source: "cli"`. For your team's
Agent language models, use `fa agent list-llm-models`.

Search public voices without signing in. In the JSON output, choose an ID
from `items[].id`.

```sh
fa voice list --query narration --language en --page-size 5 --json
```

Repeat `--source` to match any selected public source. Use `pvc`, `licensed`,
`voice_design` or `normal`. Combine with `--author-id AUTHOR_ID` to filter by
author using `items[].author.id`. Use `fa voice list --mine` for your
workspace. Add `--visibility public`, `unlist` or `private` with `--mine`.

Use `--tag` once per tag. Use `--title-language` for the language of the title and `--language` for the spoken language. These filters work on public and workspace voices and apply before pagination. For public voices, `--licensed` requires licensing rights secured by Fish Audio. The separate `--source licensed` filter selects a voice's origin.

```sh
fa voice list --source pvc --source licensed --page-size 5 --json
fa voice list --licensed --tag narration --title-language en --json
fa voice list --mine --visibility private --tag calm --language en --json
```

Replace `VOICE_ID` with your chosen ID to synthesize a new line.

```sh
fa tts "The market opens at nine." --voice VOICE_ID -o market.mp3
```

## Manage workspace voices

Use a recording you have permission to clone. Voices are private by default.

```sh
fa voice create --title "Narrator" --audio sample.wav --wait --json
```

Read `id` on success. If creation succeeded but waiting failed, read
`error.voice_id` from stderr and resume with `fa voice wait VOICE_ID`.
Check `fa voice list --mine` before retrying any uncertain creation.
For raw `POST /model` calls, use `--file voices=sample.wav` once per file
and `--field` for text. HTTP 415 rejects the upload before creation.
Correct the encoding to multipart/form-data before submitting again.

`fa voice update` supports titles, descriptions, covers, visibility and tags.
Repeat `--tag` to replace tags, use `--clear-tags` to clear them or omit both
to keep them. Use `--visibility unlist` only if anyone with the link may listen.

**Upgrading to 0.5:** Replace `fa model` with `fa voice` for all voice operations.
To inspect a private voice, use `fa voice get VOICE_ID --mine`.
Engine lists expose normalized IDs in `items[].id` and original catalog fields
in `items[].metadata`. The default source for `fa tts models` is now called
`catalog`. Omit `--source` to use it.

## Transcribe a recording

Transcription uses API credit. Files default to `transcribe-2-pro`. Fish also
processes and bills requests for the retired `transcribe-1` as `transcribe-2-pro`.
If your script specifies `--model transcribe-1`, you can omit that option.

Read `text` for the transcript and `segments` for timings in seconds.

```sh
fa asr hello.mp3 --timestamps --language en --json
```

For live streaming on `transcribe-stream-2`, pass `--live` (or `--mic`). Use
`--verbatim false` to drop fillers and false starts, or add
`--diarize true --diarization-mode pro` for enhanced speaker separation
(adds USD 0.06 per session hour, billed by the second until the session ends).

```sh
fa asr --live hello.mp3 --verbatim false --diarize true --diarization-mode standard --json
```

## Check team usage

With billing access, check daily costs across all team keys. Dates are UTC.
The report separates metered cost from credits and payments.

```sh
fa billing usage --group-by product --include-empty-days false --json
```

## Use an API key in scripts and CI

Inject the team's `FISH_API_KEY` through your secret manager. Use `--use-api-key`
to select it explicitly even if a browser session exists. Verify `team_id` and
`effective_scopes` before making requests.

```sh
fa auth key-info --use-api-key --json
```

For [speech generation](https://docs.fish.audio/cli/tts), use `-o FILE --json`
to save audio and read the requested voice and speed from the receipt.
If you get `synthesis_unconfirmed`, check team usage before retrying.
A `Retry-After` header alone cannot rule out a duplicate charge.

For example, run the tests attached to a remote Voice Agent draft. Set
`AGENT_ID` to an agent in that team and grant `agents:read` and `agents:write`.
This starts a test batch without publishing the draft.

```sh
fa agent check "${AGENT_ID:?Set AGENT_ID first}" --use-api-key --json
```

Check the exit code before consuming JSON on stdout. Only a complete passing
batch exits with `0`. Keep reports private. If interrupted, [resume the existing
batch](https://docs.fish.audio/cli/ci#resume-a-batch) using the ID on stderr.

To inspect what new sessions use, run `fa agent get-live-config "$AGENT_ID" --use-api-key --json`.
When [publishing a tested draft](https://docs.fish.audio/cli/ci#publish-only-the-tested-draft),
add `--summary --json` to return just the version number, live status, config hash
and whether a new version was created. For validation failures, check
`error.errors` on stderr for individual fields.

You can also [install the CLI skill](https://docs.fish.audio/cli/quickstart#save-your-first-mp3)
to give a coding assistant these workflows.

### Confirming Agent operations

Review the target team and agent before authorizing a change. In a terminal,
pressing Enter cancels the action. Unattended scripts using the advanced number
commands below now need `--yes` too.

| Action | Required confirmation without a terminal |
| --- | --- |
| `fa agent publish` | Add `--yes` after approving publication, even with `--body` or `--summary --json`. |
| `fa agent create-phone-call` or `fa agent call start` | Verify the agent, caller and recipient before adding `--yes`. A real call can incur charges. |
| `fa agent phone buy` or `fa agent purchase-or-import-phone-number` | Check the full month of rent due up front before passing `--yes`. The separate `fa agent phone import` command imports SIP numbers without rental fees or a confirmation flag. |
| `fa agent phone release` or `fa agent release-phone-number` | Permanent release stops future billing without refunding prepaid monthly fees. Pass `--yes` after review. |
| `fa agent delete` | Continue passing `--confirm-name "EXACT_NAME"`. The current name must match exactly. |

To delete session data, first run `fa agent sessions delete SESSION_ID --dry-run --json`.
Check the team and IDs. This preview reads the key context only. The same command
without `--dry-run` asks for confirmation. Scripts must supply `--yes` and can
pin the reviewed team with `--team-id`. Deletion permanently removes transcripts,
recordings and analysis. Billing records and session stubs remain. Inspect
`results[]` on exit 1 and check each ID before retrying.

Reading a body with `--body -` also requires `--yes` for publishing, deleting session data or dialing.
A missing confirmation exits with `2` and reports `confirmation_required` on
stderr with `--json`. A flag records the caller's intent. Keep any required
human approval in your workflow.

For calls, save a unique `--idempotency-key` and the exact request before
sending. If the outcome is unknown, check sessions first. To recover within
24 hours, use the same key and unchanged request.

If Live 3 rejects setup (HTTP 422), check the agent language and voice before
trying again. With `--json`, look for `error.upstream_code=live3_setup_unsupported`,
the known causes in `error.reasons` when available, and `error.next_action`.
For an existing session, `fa agent call get SESSION_ID` explains a Live 3
refusal separately from a successful fallback. Never redial automatically.
Confirm the recipient and get fresh approval for another call.

## Configure language voices and transfers

In `fa agent update-draft-config`, set `voice.additional_voices` to a list of
`language` and `voice_id` pairs. Omit the list to keep it or send `[]` to clear it.
The first entry for each language wins. The primary language uses the main voice.
Built-in Live 3 voices only support English.

For a warm transfer with `warm_connect` set to `confirm`, the recipient can
press `warm_accept_key` (one digit, `*` or `#`) or speak to accept. Use `null`
to turn off the key. Send the complete `conversation.transfer_destinations`
list and mention the key in any fixed briefing. Review the draft before publishing.

## Share session context with a custom LLM

Set `config.llm.custom.send_session_context` in the JSON for `fa agent create`,
or `llm.custom.send_session_context` with `base_url` and `model` for
`fa agent update-draft-config`. The default is `false`. Enable it only if the
endpoint should receive phone numbers, variables and metadata on each request.
Omitting the setting keeps it for the same URL. A new URL defaults to `false`.
Review the [session fields](https://docs.fish.audio/agents/build/custom-llm#session-context)
before publishing.

## Add a web page to an agent

Use `fa agent create-knowledge-source --url URL --refresh-frequency weekly --json`
to create a shared source. Save `knowledge_source_id` and [attach it to the draft](https://docs.fish.audio/cli/agents#use-a-web-page-as-a-knowledge-source).
Choose `off`, `daily` or `weekly`. For a duplicate page, inspect
`error.knowledge_source_id` before reusing the existing source.

## Copy a Voice Agent to another team

With the source team signed in, choose the live version or replace `--live` with
`--draft`. Keep the file private. It contains prompts and resource IDs.

```sh
fa agent export "${AGENT_ID:?Set AGENT_ID first}" --live -o transfer.json
```

Set `FISH_API_KEY` to the **destination** team's key. Check the destination and
[map dependencies](https://docs.fish.audio/cli/agents#copy-an-agent-to-another-team)
before creating a draft.

```sh
fa agent import transfer.json --use-api-key --dry-run --json
```

For multilingual agents, fill in each library voice listed in `map_template`
with an accessible destination voice ID. For example,
`/voice/additional_voices/0/voice_id` refers to the first additional language.
Keep the language order unchanged. Built-in Live 3 names need no mapping.

A blocked plan exits with `1` and prints `blockers` on stdout. Run
`fa agent import --help` for confirmation and recovery steps. Import never
publishes the draft or moves a phone number.

If verification fails after creation, inspect the destination draft and repeat
the dry run with the original transfer file and mappings. Reuse that file to
resume. A new export generates a different import ID and can create another draft.

## Inspect outbound campaigns

```sh
fa agent campaign list --json
fa agent campaign report CAMPAIGN_ID
fa agent campaign contacts CAMPAIGN_ID --outcome OUTCOME_ID --json
fa agent campaign contacts CAMPAIGN_ID --funnel-step STEP_ID --json
fa agent call list --campaign-id CAMPAIGN_ID --json
fa agent do-not-call list --help
```

Replace `CAMPAIGN_ID` with an `id` from the first command. Use IDs from the
report for an exact outcome or a funnel step and later steps in that funnel.
Both filters also work on `campaign export`. The report estimates re-evaluation
for the entire campaign without starting it or charging you. Use `--json` for
`outcomes.outdated` and call breakdowns.

Creating a campaign
saves a draft. Starting or resuming it can place billable calls and requires
`--yes`. Review the [campaign safeguards](https://docs.fish.audio/cli/agents#outbound-campaigns)
before adding contacts or changing the do-not-call list.

## Explore commands

These lookups work offline.

```sh
fa --help
fa tts --help
fa agent --help
fa api show POST /v1/tts --json
```

| Task | Guide |
| --- | --- |
| Switch teams, check permissions, or top up credit | [Authentication and teams](https://docs.fish.audio/cli/authentication) |
| Apply a pronunciation dictionary, edit audio, or use Duplex | [Speech generation](https://docs.fish.audio/cli/tts) |
| Design or clone a private voice | [Voices](https://docs.fish.audio/cli/voices) |
| Follow a live transcript from a microphone or file | [Speech to text](https://docs.fish.audio/cli/asr) |
| Review draft changes, publish, roll back, or manage calls | [Voice Agents](https://docs.fish.audio/cli/agents) |
| Test before publishing | [CI and automation](https://docs.fish.audio/cli/ci) |

## Update

Run `fa update --check` to check your installation channel without installing anything.
Use `fa update policy` to see your current preference and its source. To change it,
run `fa update policy notify` or `fa update policy off`. Both command names share
your user preference. Upgrading the CLI keeps your existing choice. Homebrew,
APT, pinned, mirror and source installs start with notices off unless you opt in.

For a standalone installation, these commands install the latest stable release
without prompting and show the installed version.

```sh
fa update
fa --version
```

For Homebrew, use `brew upgrade fishaudio/tap/fishaudio`. For APT, use
`sudo apt update && sudo apt install --only-upgrade fishaudio`.

## Credentials and privacy

Run `fa auth logout` to revoke the device grant before uninstalling. This leaves
`FISH_API_KEY` unchanged. Protect the [local credential store](https://docs.fish.audio/cli/authentication#protect-your-session)
and keep it out of Git and CI caches.

API requests and WebSocket handshakes include the CLI version, OS and CPU
architecture in the standard User-Agent header. Fish Audio uses these fields
in server logs to understand API usage and diagnose failures. The CLI sends
no separate analytics events or command history.

With notices enabled, a successful online command in an interactive terminal can
start a daily background check of public version metadata on GitHub for your
installation channel. A later command shows one notice per new version on stderr.
Checks skip CI, redirected streams, offline commands and JSON output. Failed
checks back off for about six hours. Set `FISHAUDIO_UPDATE_CHECK=0` or `1` to
override the preference for a process. Explicit `fa update --check` still works.

## Contribute

[Development and releases](CONTRIBUTING.md) · [Report a security issue](SECURITY.md) · [Apache-2.0](LICENSE)

Run `fa licenses` offline for the project license and [dependency notices](THIRD_PARTY_NOTICES.txt).
