# Fish Audio CLI

Use `fishaudio` or `fa` to sign in to Fish Audio, check team API credit, find public voices, generate and play speech, and browse the public API catalog.

[Quickstart](https://docs.fish.audio/cli/quickstart) · [Command reference](https://docs.fish.audio/cli/reference) · [Troubleshooting](https://docs.fish.audio/cli/troubleshooting)

[Contributing](CONTRIBUTING.md) · [Report a security issue](SECURITY.md) · [Third-party notices](THIRD_PARTY_NOTICES.txt)

Run `fa licenses` offline to read the project license and dependency notices, including source links.

## Install precompiled binaries

Choose one method to avoid duplicate copies of `fa` on your PATH. Use [Homebrew](#homebrew) on macOS or Linux, [APT](#apt) on Debian or Ubuntu, or the installer below.

On Linux, check your architecture with `uname -m` and your glibc version with `getconf GNU_LIBC_VERSION`. The Linux binaries require glibc 2.34 or later on x86-64 (amd64) and 2.39 or later on ARM64 (aarch64).

### Install with a script

The installer downloads the binary for your platform from [GitHub Releases](https://github.com/fishaudio/fish-audio-cli/releases/latest) and verifies its SHA-256 checksum. For restricted releases, use the [GitHub CLI instructions](#install-with-github-cli).

macOS and Linux (including glibc-based WSL)

```sh
curl -fsSL https://fish.audio/install.sh | sh
```

Windows x64 (PowerShell 5.1 or later)

```powershell
& ([scriptblock]::Create((irm https://fish.audio/install.ps1)))
```

### Package managers

#### Homebrew

On macOS or Linux, install from the [Fish Audio tap](https://github.com/fishaudio/homebrew-tap).

```sh
brew install fishaudio/tap/fishaudio
fa --version
```

#### APT

On Debian or Ubuntu with `curl` and `sudo` installed, run this once to add the [signed Fish Audio repository](https://github.com/fishaudio/apt). It verifies the signing key and limits its use to this repository.

```sh
(
  set -e
  key=$(mktemp)
  trap 'rm -f "$key"' EXIT
  curl -fsSL https://fishaudio.github.io/apt/fishaudio.gpg -o "$key"
  echo "0c9de7ed07d9f868b5c90f1e6a19a285fa9f34eee982ac5119380833259b8644  $key" | sha256sum -c -
  sudo install -Dm644 "$key" /etc/apt/keyrings/fishaudio.gpg
  echo 'deb [signed-by=/etc/apt/keyrings/fishaudio.gpg] https://fishaudio.github.io/apt stable main' | sudo tee /etc/apt/sources.list.d/fishaudio.list
  sudo apt update
  sudo apt install fishaudio
  fa --version
)
```

#### Update or uninstall

Upgrade with `brew upgrade fishaudio/tap/fishaudio` or `sudo apt update && sudo apt install --only-upgrade fishaudio`. Use `brew uninstall fishaudio/tap/fishaudio` or `sudo apt remove fishaudio` to uninstall. The CLI leaves package-managed binaries to the package manager.

### Install with GitHub CLI

<a id="download-with-a-github-account"></a>
<details>
<summary>Install using an authenticated GitHub account</summary>

Sign in to GitHub CLI (`gh`) with an account that can open the [release](https://github.com/fishaudio/fish-audio-cli/releases/latest). Run the line for your shell in an empty directory. If the download reports `release not found` or HTTP 404, run `gh auth status` in that directory and check the active account.

macOS and Linux:

```sh
gh release download -R fishaudio/fish-audio-cli -p install.sh && sh install.sh --github-cli
```

Windows PowerShell:

```powershell
gh release download -R fishaudio/fish-audio-cli -p install.ps1; if ($LASTEXITCODE) { throw 'Installer download failed' }; & .\install.ps1 -GitHubCli
```

To upgrade, repeat the line in a fresh directory. To pin a release, pass its tag (for example `v0.1.1`) to `gh release download` and the matching version to the installer with `--version` or `-Version`.

The default install directory is `~/.local/bin`. Override the installation root with `FISHAUDIO_INSTALL_ROOT` or the installer's `--root` / `-Root` option. When installing from a release mirror, use `FISHAUDIO_RELEASE_BASE_URL` or `--base-url` / `-BaseUrl` and omit the GitHub CLI flag. To uninstall, run the same script with `--uninstall` on macOS/Linux or `-Uninstall` on Windows.

</details>

After installation, run `fa --version`. If your terminal cannot find `fa`, add `$HOME/.local/bin` to your shell's `PATH` on macOS/Linux, or open a new PowerShell window on Windows.

### Try the CLI

```sh
fa --version
fa --help
fa api list --json
fa auth login
fa team current
fa billing balance
fa tts "Hello from Fish Audio" --play -o hello.mp3
```

The API catalog works offline. Login opens your browser to select a team. The final command uses that team's API credit to synthesize, play and save the sample.

### Check for updates and self-update (standalone installer)

```sh
fa update --check
fa update --check --json
fa update
fa update --version 0.1.1 --force
```

`fa update` (alias `fa self-update`) queries the latest release, verifies `SHA256SUMS` before extracting, runs a `--version` sanity check on the staged binary, and replaces the installation atomically while preserving the `fa` alias. Set `FISHAUDIO_RELEASE_BASE_URL` to point `fa update` at an internal mirror or local release directory. Set `FISHAUDIO_UPDATE_CHECK=1` to enable an optional 24-hour cached update notice on interactive terminals (never printed in `--json` or `--jsonl` modes).

## Install from a checkout

From the repository root, use stable Rust and Python 3 to install or upgrade both command names.

```sh
python3 scripts/install.py
```

On Windows run `py -3 scripts/install.py`. The installer builds one executable, `fishaudio`. The short command `fa` is a relative symlink on macOS and Linux and a hard link on Windows NTFS. Both names work in scripts and interactive shells. Plain `cargo install --locked --path .` installs the full command alone.

Add the installation root's `bin` directory to PATH. The installer uses `--root`, `CARGO_INSTALL_ROOT`, `CARGO_HOME`, or `~/.cargo`, in that order. Use the same root when upgrading or when running `scripts/install.py --uninstall`.

## Request metadata

Fish Audio API requests and WebSocket handshakes include the CLI version, operating system and CPU architecture in the standard `User-Agent` header, for example `fish-audio-cli/0.1.2 (macos; arm64)`. Fish Audio uses these fields in server logs to understand API usage and diagnose failures. The CLI sends no separate analytics requests or local command history. The optional update check described above is independent of API usage.

## Sign in

```sh
fa auth login
fishaudio auth status --json
fa auth logout
```

Sign-in opens the Fish Audio consent page in your browser. Choose your team and return to the terminal. Both command names read the same OAuth session and device API key. Login grants a scoped key for the selected team. A billing-only role receives an OAuth session for balance and top-ups. On macOS and Linux, `~/.fishaudio/auth.json` contains the tokens in plain text. The CLI creates the directory with mode `0700` and the file with mode `0600`. Processes running as your user can read it. On Windows, `%USERPROFILE%\.fishaudio\auth.bin` contains tokens encrypted for your Windows account with DPAPI. Status refreshes an expiring session. Logout revokes the device grant and removes local credentials. If revocation cannot be confirmed, check the team and key ID in ~/.fishaudio/pending-revocations.json on the API Keys page.

## Use a headless server or CI runner

Supply a team API key through the runner's secret manager as `FISH_API_KEY`. When no local browser session exists in `~/.fishaudio` (or `$FISHAUDIO_CONFIG_DIR`), commands automatically fall back to `FISH_API_KEY`. When a local browser session exists, pass `--use-api-key` explicitly to override it (so a read-only local session never silently escalates to `FISH_API_KEY`).

```sh
fa auth key-info --json
fa billing balance --use-api-key --json
fa tts "Hello from the server" --use-api-key -o hello.mp3
```

`fa auth key-info` reads the team, key type, name and effective scopes of the key supplied through `FISH_API_KEY`. For an isolated CI workspace, set `FISHAUDIO_CONFIG_DIR` to a new path and let the CLI create it. On macOS and Linux, a pre-existing directory must belong to the runner account and have mode `0700`.

Use a scoped key with `billing:read` to check balance or `tts:write` to synthesize speech. The key's team pays for synthesis.

## Find a public voice

Search by keyword or language, then pass the ID from the first column to TTS:

```sh
fa voice list --query narration --language en --page-size 5
fa voice get <voice-id>
fa tts "Here is a short preview." --voice <voice-id>
```

Public voice lookup works without signing in. Lists start at `--page 1` with 10 voices per page. Use `--page-size` from 1 to 100 and `--page 2` for the next page. For scripts, `fa voice list --json` returns `items[].id` and `has_more`. An empty page has an empty `items` array. The API can cap search totals, so check `total_is_exact` before using `total` as a catalog count. Use `fa voice get <voice-id> --json` for the title, description, author, languages, tags, type and state.


### Workspace voices

Use `--mine` to list or inspect voices in the signed-in team's default workspace. Pass `--workspace ID` to select another workspace you belong to. A read-only login can list and inspect voices. Creating, editing and deleting a voice require write access to the workspace.

```sh
fa voice list --mine
fa voice create --title "Practice voice" --audio sample.wav --text "The words in the sample." --json
fa voice get VOICE_ID --mine
fa voice update VOICE_ID --title "Practice narration"
fa tts "Let's hear the new voice." --voice VOICE_ID
fa voice delete VOICE_ID --yes
```

New voices are private. Repeat `--audio` for multiple recordings and supply one `--text` per file, or omit all transcripts for automatic transcription. Deletion is permanent. After an interrupted creation, search by title with `fa voice list --mine --query TITLE` before creating again.

### Pronunciation dictionaries

Create a team dictionary, then publish the complete ordered rule list. A rule can replace a word with ordinary text (`alias`) or a phonetic pronunciation (`phoneme`). Publishing creates an immutable version. This shell example uses jq to read the returned IDs.

```sh
id=$(fa dictionary create --name "Studio terms" --json | jq -er .id)
v1=$(echo '[{"key":"FA","value":"Fish Audio","type":"alias"}]' |
  fa dictionary version publish "$id" --rules - --json | jq -er .id)
v2=$(echo '[{"key":"FA","value":"Fish Audio Studio","type":"alias"}]' |
  fa dictionary version publish "$id" --base "$v1" --rules - --json | jq -er .id)
fa dictionary version compare "$id" "$v2" --base "$v1"
fa tts "Welcome to FA." --dictionary "$id:$v2"
fa dictionary version archive "$id" "$v1" --yes
fa dictionary archive "$id" --yes
```

Use `--rules FILE.json` to read rules from a file. Save the `.items` array from `fa dictionary version get ID VERSION --json` to edit an existing snapshot. If a publish returns HTTP 409, inspect the latest version and reconcile the changes before publishing again. Use `fa dictionary list` or `fa dictionary version list ID` with `--cursor` to continue a page. API key access uses `--use-api-key` and requires `models:read` or `tts:write` for reads, `models:write` for writes.

### Voice Design

```sh
fa voice design "A warm, relaxed adult narrator" --language en --text "The sun is coming up."
fa voice design "A clear, measured adult voice" --language en -n 3 -o candidate.wav --json > design.json
fa voice create --from-design design.json --candidate 2 --title "Studio narrator" --json > voice.json
fa tts "Here is another line in the new voice." --voice "$(jq -er .id voice.json)"
```

Use `-n` / `--count` (1–4) to generate multiple candidates (`STEM-1.wav..STEM-N.wav`) and pick one with `fa voice create --from-design design.json --candidate N`. Optional tuning parameters include `--seed`, `--speed`, `--num-step`, `--guidance-scale` and `--instruct-guidance-scale`. Omit `-o` for a temporary preview, specify a new WAV path to save it, or add `--play` to hear the saved file. Keep the original WAV alongside the JSON receipt. Create imports the signed WAV and transcript into a private workspace voice. Use the created voice's `id` for TTS. You can also supply the original WAV and signature explicitly with `fa voice create --audio candidate.wav --title NAME --signature SIGNATURE`.

Design receipts include the original prompt and any features returned for each candidate. Older receipts still work. When you save a voice, the prompt becomes its description. Use `--description "…"` to replace it or `--description ""` to leave it blank. Keep receipts private.

The selected signed audio becomes the default preview without another synthesis request. Use `--no-sample` to skip the preview or `--cover` to supply an image instead of a preset. Ordinary unsigned recordings stay private without a preview.

The CLI suggests tags from the selected candidate’s features when available. Repeat `--tag` to replace these suggestions. The server can fill missing categories from the description.

```sh
fa voice create --from-design design.json --candidate 2 --title "Night reader" \
  --description "A calm narrator" --tag narration --tag calm --cover portrait.webp --no-sample
```

For automation, pass `--use-api-key` to explicitly use `FISH_API_KEY`. Scoped keys need `models:read` for workspace lookup, `models:write` for changes and `voice_design:write` for design. The design request runs once. If the connection drops, another invocation can incur another charge.

## Manage reusable voice models

Upload your own recording and wait for a private voice model to become ready. Use its returned `id` with `tts --voice`. If waiting is interrupted, resume with `fa model wait ID`.

```sh
fa model create --title Narrator --audio sample.wav --text 'The recorded words.' --wait --json
fa model get ID --json
fa model update ID --title 'Studio narrator'
fa model delete ID
```

Deleting a model prompts for its ID. Scripts can pass `--yes`. Use `fa voice list` to search voices and `fa tts models` to look up synthesis engines.

## Team account and credentials

```sh
fa auth key-info --device --json
fa billing plan --json
fa audit list --since 2026-12-01T00:00:00Z --limit 25 --use-api-key --json
fa auth token mint --scope tts:write --ttl-seconds 60 --use-api-key --json
fa auth revoke-exposed --stdin --yes < exposed-keys.txt
```

Audit access requires an entitled team and an owner/admin scoped key with `audit_log:read`. Minting requires `tokens:mint` and the requested scopes. Mint JSON contains a single-use secret. Supply exposed keys one per line on stdin or with `--file`. Acknowledgement confirms receipt of the report.

## Play a local audio file

`fa play` plays an existing file through the default audio output. In an interactive terminal, the Fish Audio preview shows the filename, playback time and, for supported codecs, a live waveform. Narrow terminals show a compact progress line. Press Ctrl-C to stop. Use `--json` to play the file and get a receipt on completion.

Playback works offline, requires no login and uses no API credit. On Linux, install `ffplay` or `mpv` and select an audio output device.

```sh
fa play hello.mp3
fa play "voice samples/narration.wav"
```

## Check API credit and generate speech

```sh
fa auth login
fa billing balance
fa tts "Hello from Fish Audio"
fa tts "Hello from Fish Audio" -o hello.mp3 --play
```

`fa auth login` requests one permission to operate the selected team as you, including actions that use API credit. Use `fa auth login --read-only` to view team data, including your balance and existing top-up status. Both modes respect your current team role. Synthesis connects directly with that key.

If the browser returns and token exchange fails, run `fa auth login` again for a fresh code. The CLI supports manual HTTP(S) proxies configured in macOS or Windows and standard proxy environment variables such as `HTTPS_PROXY` on servers.

Choose the synthesis model with `--model` (default `s3-pro`) and the reference voice with `--voice` (default selected by the service). Use `--latency low` to prioritize response time, `balanced` for the default trade-off, or `normal` to prioritize quality. Run `fa tts models` for the live speech synthesis catalog or `fa tts models s3-pro --json` for the provider's description, pricing and capabilities. Use `fa tts models --source elevenlabs` for the ElevenLabs-compatible catalog. The default catalog supports anonymous discovery. The ElevenLabs-compatible catalog uses the signed-in device key or `--use-api-key`. Supply text as an argument, a UTF-8 file, or standard input.

```sh
fa tts "Listen to the first sentence while the rest arrives." --model s3-pro --latency low
fa tts --file script.txt --play -o narration.mp3
printf '%s' 'Hello from the pipeline.' | fa tts --stdin -o - > greeting.mp3
```

With no `-o`, the first decoded audio frames play as they arrive. The CLI keeps no preview file. With `--play -o FILE.mp3`, the same request feeds your audio device and a temporary file. The completed MP3 appears at the chosen path. An existing file is protected. Replay a saved MP3 locally to listen again without another synthesis charge.

Use `-o FILE.mp3` to save on a machine without an audio device. Use `-o -` for a stream of raw MP3 bytes on stdout. Consumers can start reading before synthesis finishes. Closing the pipe ends the command. `--json` is available for previews and named files.

The interactive preview shows the selected voice, model and latency mode. While you wait, it shows authorization and synthesis progress. During playback the fish’s tail follows the audio level and the waveform advances with playback. At the end, the terminal keeps the full clip’s waveform, duration and time to first audio (TTFA). Small terminals use a compact layout.

The timing summary splits TTFA into local preparation, the synthesis request up to its first body bytes, and buffering until the player accepts a frame. The synthesis interval includes network and service time. Set `NO_COLOR=1` for monochrome. JSON and raw audio output suppress the live display.

| JSON field | Timing boundary |
| --- | --- |
| `setup_ms` | From validated input to sending the synthesis request. Includes output setup, loading the local device or environment key. |
| `ticket_ms` | Always `null` when synthesizing directly with an API key. Kept for receipt compatibility. |
| `response_headers_ms` | From sending the synthesis request until its response headers are available. |
| `first_byte_ms` | From sending the synthesis request to reading the first audio body bytes. Includes network time. |
| `first_frame_ms` | From the same request to decoding the first MP3 frame. |
| `ttfa_ms` | From validated input until the player accepts its first frame. Device buffering can delay audible sound. Save-only commands return `null`. |
| `receive_ms` | From the synthesis request to the end of stream processing. Playback backpressure can affect this measurement. |

macOS and Windows use the default audio output. Linux playback requires `ffplay` or `mpv` on PATH. Ctrl-C stops playback and closes the request with exit code 130. A network interruption can leave partial audio in a downstream pipe. Check the exit status and team usage before issuing another paid request.

### Stream text and choose an audio encoding

```sh
printf 'First phrase.\nSecond phrase.\n' | fa tts --websocket --stdin -o live.mp3 --json
fa tts "Fish Audio makes speech." --format wav --sample-rate 16000 -o speech.wav
fa tts "A new line." --reference-audio speech.wav --reference-text "Fish Audio makes speech." -o new.mp3
```

Use `--websocket` for the plain bidirectional TTS protocol. Each newline flushes text while stdin stays open; EOF finishes synthesis. MP3, WAV, signed 16-bit little-endian mono PCM, and Ogg Opus can be saved. Set `--format` to match the filename. On macOS and Windows, MP3, WAV and PCM stream directly through the native audio output with live TTFA and waveform preview; Opus playback uses `ffplay`. Prosody and sampling options (`--speed`, `--volume`, `--normalize-loudness`, `--normalize`, `--language`, `--temperature`, `--top-p`, `--chunk-length`, `--repetition-penalty`) are supported on `fa tts`. WAV lengths are finalized on completion. An incomplete named output is discarded.

### Duplex Converse

```sh
fa duplex converse --use-api-key --say 'Welcome to Fish Audio.' -o reply.wav --json
fa duplex converse --use-api-key --input caller.wav --jsonl -o conversation.wav
```

Use a team key with `realtime:write`. Each call starts a billed live session. Supply reply text from your application or LLM. In JSON Lines mode read stdout concurrently, send `reply.text` on stdin and react to `turn.committed`, `reply.interrupted` and `reply.done`. The CLI sends caller audio or silence at session speed. With no output file, audio events carry base64 PCM for playback. See `fa duplex converse --help` for the frame examples and completion rules. [Duplex protocol](https://docs.fish.audio/api-reference/endpoint/websocket/duplex-api-converse)

### Generate speech with word timestamps

Use `--timestamps` when the full text is ready. The CLI submits it once over HTTP, plays or saves MP3 frames as they arrive over SSE, and prints the final word times when synthesis finishes. For a separate timing file, redirect the JSON receipt:

```sh
fa tts "We can leave now." --timestamps -o timed.mp3 --srt timed.srt --vtt timed.vtt --play --json > timing.json
jq '.timing.segments[] | [.start, .end, .text]' timing.json
```

Passing `--srt PATH` or `--vtt PATH` automatically requests word timestamps (unless `--live` is already selected) and exports verbatim synchronized subtitles.

Use `--live` to send text as it becomes available over a single WebSocket. Try it interactively:

```sh
fa tts --live --stdin
```

Type a sentence and press Return to hear it while the input is still open. Type the next sentence, press Return again, then send EOF (Ctrl-D on macOS/Linux, Ctrl-Z and Return on Windows). Piped UTF-8 text also works: a newline asks the service to synthesize the buffered text immediately, and EOF drains the remaining audio. Add `-o live.mp3 --json > live.json` to save a recording and its timing receipt.

Both modes use the selected model, voice and billing team. In JSON, `duration_seconds` is the decoded MP3 duration. Each item in `timing.segments` has `text`, `start` and `end` in seconds from the beginning of the recording. The service can align Chinese by character. The CLI applies alignment revisions before printing the final times. Check `timing.alignment_status` for `complete`, `partial` or `unavailable` when using the result for captions. With `-o -`, stdout carries MP3 bytes and stderr carries the final timestamps.

## Transcribe and edit audio

Use `fa asr models` to list recognition engines in the public compatibility catalog and `fa asr models transcribe-2-pro --json` to inspect one. The catalog describes batch engines today. Run `fa asr --help` for the supported realtime models.

Use a recording such as a WAV, MP3, FLAC or M4A file. `fa asr` prints the transcript; `--timestamps` includes the timed segments provided by the model. Start and end times are seconds from the beginning of the recording. Models can return word or character boundaries. The default batch model is `transcribe-2-pro`; use `--model` to select another supported batch model (such as `transcribe-1`).

```sh
fa asr take.wav
fa asr take.wav --timestamps --language en --json
fa asr take.wav --model transcribe-2-pro --timestamps --diarize true --keyterm "Fish Audio" --verbatim false --text-format written --json
```

Batch Pro JSON preserves the service response, including speaker turns and request ID when supplied. Repeat `--keyterm` for additional spellings. See `fa asr --help` for exact or bounded speaker counts and event tags.

Use the transcript to find the span to change. Pass the complete revised script, including the speech before and after the change. In this example the middle sentence falls between 1.5 and 3.2 seconds. Choose the times from your own recording.

```sh
fa audio infill take.wav --start 1.5 --end 3.2 \
  --transcript "It is a sunny day. We leave at five. Please bring your bag." \
  -o revised.wav --play
```

Equal start and end times insert speech at that point. To continue a clip, use `--prefix` and the full new script. Supply both `--prefix first.wav` and `--suffix last.wav` to generate the missing speech between two clips. The service uses `drama-3` and returns the complete recording; its duration may change.

Omit `-o` to play the result using a temporary WAV. Use a new `.wav` or `.mp3` path to save it, or add `--play` to hear the saved file. Use `-o` with `--json` for a receipt containing the path, duration in seconds, byte count and model. An interrupted transfer leaves the destination untouched.

ASR and infill use the signed-in team's API credit. For an explicit API key, add `--use-api-key`; scoped keys require `stt:write` for ASR or `tts:write` for infill. If the service received a request but the result is uncertain, check team usage before generating again.

### Transcribe live audio

Use the default microphone, or replay a recording at its original pace. Each command opens one billed realtime ASR session for the selected team.

```sh
fa asr --mic --language zh
fa asr --live meeting.mp3 --language en
fa asr --live meeting.wav --timestamps --json > transcript.json
fa asr --live meeting.wav --jsonl > events.jsonl
```

In a terminal, the draft line updates as you speak, with a live input level meter in `--mic` mode and elapsed progress in `--live FILE` mode. Turn detection defaults to `auto`; override with `--turn-mode auto|vad|manual`, `--silence-timeout-ms`, and `--eager`. Add `--fast` with `--live FILE` to stream recordings at 8x speed. Live `transcribe-stream-2` also supports `--diarize`, `--tag-audio-events`, `--text-format`, `--primary-speaker`, and `--keyterm`. Each confirmed turn goes to stdout once. For microphone input, press Ctrl-C once to stop capture and collect the last turn. A second Ctrl-C exits immediately. A recording finishes at EOF. A dropped connection returns a nonzero exit status, and a new invocation starts a new billable session.

`--json` writes the complete transcript after the service confirms completion. Read `text`, `turns` and `duration_ms`. Live turn boundaries and optional word times are milliseconds from the beginning of the input. For streaming integrations, `--jsonl` flushes each `session_started`, `draft`, `committed` and `session_done` event to stdout. Use the latest draft for its `turn_index`, take final text from `committed`, and check the exit status and completion event.

Live input supports 8, 12, 16, 22.05, 24, 32, 44.1 and 48 kHz. For a recording at another rate, convert it to a 16 kHz mono WAV first.

Realtime defaults to `transcribe-stream-2`, which accepts a language hint. Select `--model transcribe-stream-1` for the other realtime model. Use `--use-api-key` for a team key with `stt:write`. macOS and Windows use the system input device. Allow microphone access for your terminal if prompted. Linux microphone capture uses `arecord` from `alsa-utils`. File transcription works without a microphone or capture utility. [Realtime ASR protocol](https://docs.fish.audio/api-reference/endpoint/websocket/asr-realtime)

## Top up team API credit

Sign in with `fa auth login` to grant team access, then use a team where you have the owner, admin or billing role. Enter a one-time amount in USD from 1.00 to 10000.00. Open the printed link to pay.

```sh
fa billing top-up --amount 5
fa billing top-up status <reference>
fa billing top-up status <reference> --wait
```

An interactive terminal shows a small, single-line indicator while the payment link is being created. The link and order reference replace the animation when ready.

The terminal waits up to ten minutes for credit to reach the selected team. Ctrl-C ends the wait. Use the order reference to check again. A completed payment can show `processing` while credit is being posted. For scripts, `--no-wait --json` returns the payment URL and reference immediately. With `--wait` or the default creation flow, `--json` writes the final result to stdout and initial checkout details to stderr. A failed or expired order ends the wait with a nonzero exit code.

If creation is interrupted before the link arrives, retry with the same amount and the printed request ID within 23 hours using `--request-id`.

## Work with Voice Agents

Use `fa team current` to inspect the active OAuth team and `fa team switch` to choose another team in the browser. For automation, supply `FISH_API_KEY` and add `--use-api-key` to each Agent command. The selected credential determines the team.

```sh
fa agent list --json
echo '{"name":"Receptionist"}' | fa agent create --body - --json > created.json
agent_id=$(jq -er .agent_id created.json)
fa agent pull "$agent_id" --dir receptionist
fa agent diff --dir receptionist
```

Commit `receptionist/agent.json` to track the draft, attached tools and tests together. Use `fa agent pull AGENT_ID --dir receptionist --force` to refresh an existing directory in place. Edit `config.prompt.first_message`, then run `fa agent diff --dir receptionist` (add `--exit-code` in CI to exit 1 when drift exists). To attach an existing tool or test, edit `config.tools.tool_ids` or `test_ids`; removing an ID and its definition detaches it cleanly. To declaratively create a new tool or test from `agent.json`, add a `"new:<alias>"` entry under `tools` or `tests` and reference `"new:<alias>"` in `config.tools.tool_ids` or `test_ids`—`push` creates it, binds the returned ID, and writes back canonical `agent.json`. Use the public API's explicit null or empty value to clear an editable field. For a write-only credential, use `{"$env":"WEBHOOK_SECRET"}` in place of its value and supply the variable at push time. The push receipt refreshes the file from the server.

```sh
fa agent push --dir receptionist
fa agent diff --dir receptionist
fa agent list-agent-versions "$agent_id"
```

When a tool or test is shared, `diff` lists the other agents affected. After reviewing those IDs, use `push --dir receptionist --update-shared` to update it in place for every reference. A remote change invalidates the local revision. Pull into a second directory and reconcile your edits before pushing. Push updates the draft. Publish and rollback are separate commands.

### Test a draft in CI

Attach at least one test. This example runs every attached test and publishes the same draft only after every result passes. The batch ID is printed to stderr as soon as the API returns it. Resume an interrupted wait with `fa agent check "$agent_id" --use-api-key --batch BATCH_ID --json`.

```sh
set -e
fa agent check "$agent_id" --use-api-key --timeout 600 --json > report.json
jq -e '.publish_body' report.json > publish.json
fa agent publish "$agent_id" --use-api-key --body publish.json --json
```

The report contains the individual runs in `.batch.runs`. A cancelled run, a result needing review, an incomplete result or a timeout causes a nonzero exit. Publishing with a stale config hash returns HTTP 409. To restore an earlier live version, first inspect `list-agent-versions`, then use `fa agent rollback AGENT_ID VERSION --body rollback.json` with the current version in `{"expected_live_version":2}`.

### Phone calls, sessions and recordings

For recorded disclosures, run `fa agent create-disclosure-clip --file disclosure.wav --json` and set `config.prompt.disclosure.mode` to `audio` and `config.prompt.disclosure.audio_asset_id` to the returned ID. Inspect clips with `fa agent list-disclosure-clips`. After `fa agent delete-disclosure-clip ASSET_ID`, affected agents speak the disclosure text. Use `fa agent preview-background-sound ASSET_ID --json` for a temporary audio URL. Keep the URL out of logs.

Call mode defaults to `pipeline`. For teams enabled for realtime preview, set `config.mode` to `realtime` for supported English calls. Tests and unsupported calls continue to use the pipeline.

For a custom LLM, set `config.llm.custom.response_timeout_ms` in `agent.json` to an integer from 1000 to 60000 milliseconds or `null`. In a draft patch for `fa agent update-draft-config`, the path is `llm.custom.response_timeout_ms`.

Use `fa agent --help` to discover commands for phone numbers, SIP, sessions, knowledge, integrations and testing. Each operation lists its path arguments, options and input fields. Use `--body FILE` or `--body -` for JSON. File uploads take a local path.

```sh
fa agent phone search --country-code US
fa agent phone buy --number "$available_number" --label "Test line"
fa agent phone list --json
fa agent call start --agent "$agent_id" --from-number-id "$number_id" --to "$recipient" --idempotency-key "$call_key"
fa agent call list --agent-id "$agent_id"
fa agent call get SESSION_ID
fa agent call recording SESSION_ID --track agent -o agent.ogg
```

Buying a number starts a recurring rental. The grouped commands prompt before buying, releasing, dialing or ending a call. Scripts can confirm with `--yes`. Use `fa agent phone import --help` for SIP and `fa agent create-phone-call --help` for advanced call overrides. An outbound call uses a published agent, an owned number and the recipient's E.164 phone number. Give the call an `--idempotency-key` and reuse that key with the same body to recover an uncertain submission. Recording downloads require a ready track and a new output path.

To permanently delete an agent, run `fa agent delete AGENT_ID` and type its full current name at the prompt. Scripts must pass the expected name explicitly, for example `fa agent delete AGENT_ID --confirm-name "Receptionist"`. A mismatch cancels the deletion.

## Discover and call public APIs

```sh
fa api list
fa api show POST /v1/tts --json
```

List and show work offline. Each entry includes the CLI command, credentials, API key permission, input parameters and documented response codes. The catalog tracks the [public API specification](https://docs.fish.audio/api-reference/openapi.json).

Use `fa api protocols --json` to list the four native WebSocket endpoints. Inspect one with `fa api show WS /v1/duplex/converse --json`. For an HTTP request body, use `fa api show PATCH '/v1/agent/agents/{agent_id}/config' --schema --json`. Read `request_schema.content` for accepted media types and `response_schema.content` for status-specific results. Each has local definitions for nested fields. These describe wire payloads. Named commands can return their own receipts.

```sh
fa api call GET /model --query page_size=1 --json
fa api call GET /v1/agent/agents --query page_size=1 --json
fa api call GET '/wallet/{user_id}/package' --param user_id=self --use-api-key --json
fa api show GET /v1/audit-logs
fa api call GET /v1/audit-logs --query limit=1 --use-api-key --json
```

Pass the exact method and path template from the catalog. Use repeated `--query NAME=VALUE` options for filters. For audit logs, copy the returned `next_cursor` into `--query "cursor=$cursor"`. The audit endpoint requires a scoped key with `audit_log:read` created by an owner or admin of a team with audit logging enabled. Agent and wallet operations use the signed-in team's device key by default. For audit and token minting, supply an appropriately scoped key with `--use-api-key`.

For JSON requests, pass `--body FILE` or `--body -` for stdin. Voice model uploads also accept multipart `--field title=Sample` and `--file voices=sample.wav` arguments. See `api show` for the other required fields. A successful empty response returns its HTTP status in JSON. Use the named media commands for audio playback, timestamps and WebSockets, and the named Agent commands for mutations. For example, `fa agent delete` prompts for the current Agent name.

## Development

Pull requests and pushes run the regression suite with loopback-only networking on Linux and macOS. Run the Linux check locally with Docker and BuildKit:

```sh
docker build --progress=plain -f tests/offline.Dockerfile .
```

The build downloads Rust dependencies first. The Rust and installer tests then run with only loopback networking, synthetic credentials and fixture audio. They can run without a Fish Audio account or API credit. Hardware playback is an opt-in test.

For native development and a separate comparison with the current public API specification:

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover -s tests -p 'test_*.py'
curl -fsS https://docs.fish.audio/api-reference/openapi.json -o /tmp/fishaudio-openapi.json
python3 scripts/check_catalog.py /tmp/fishaudio-openapi.json
```


### Publish a release

Set the package version in `Cargo.toml`, update `Cargo.lock` and merge the reviewed change into `main`. Once the regression workflow passes for that commit, push its version tag. For example, from the tested commit:

```sh
git tag -a v0.1.3 -m "Fish Audio CLI 0.1.3"
git push origin refs/tags/v0.1.3
```

The Release workflow verifies the main regression and security jobs for the exact commit, scans for secrets and known dependency vulnerabilities, then checks that the tag matches the package version and points to a commit on `main`. It builds and runs the packaged executable on each target, then publishes the archives, `SHA256SUMS`, installers and update metadata to GitHub Releases.

### Publish to Homebrew and APT

Stable tag releases also produce native amd64 and arm64 Debian packages. After **Release** succeeds, check the separate [Publish package repositories](.github/workflows/distribute.yml) run on `main`. It syncs only the latest public stable tag and verifies the build commit before using the published checksums and archives. Rebuilding that tag can retry the sync without replacing the release. Check both sync jobs and the APT Pages deployment before announcing availability.

For initial setup:

1. Install a dedicated GitHub App with Contents read/write access on `fishaudio/homebrew-tap` and `fishaudio/apt` only. Allow it to push to their default `main` branches. Set the CLI repository variable `DISTRIBUTION_APP_CLIENT_ID` for this app. Restrict the `distribution` GitHub environment to `main` and protected `v*` tags. Store `DISTRIBUTION_APP_PRIVATE_KEY` in that environment.
2. Store a dedicated ASCII-armored, noninteractive OpenPGP signing key in the same environment as `APT_SIGNING_KEY`. Keep a secure backup. Enable GitHub Pages on the root of the APT repository's `main` branch. The first sync publishes the public key. A different key requires an explicit rotation.
3. Run **Publish package repositories** from `main` after making the release public, or to retry a failed sync. Both channels can be retried independently. Verify the formula and the signed APT index after Pages deployment before announcing availability.
