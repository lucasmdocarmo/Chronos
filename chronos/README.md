# Chronos

Chronos runs AI agents, teams of agents and workflows on your own computer. It is one Rust program that holds the server, the database and the dashboard.

## Start

You need [Rust](https://rustup.rs) 1.94.1 or later and a C compiler:

- macOS: `xcode-select --install`
- Debian or Ubuntu: `sudo apt install build-essential`
- Windows: the "Desktop development with C++" part of the Visual Studio Build Tools

Then:

```sh
./run.sh        # macOS and Linux
run.cmd         # Windows
```

The first build downloads the libraries and takes a few minutes. After that the dashboard opens at <http://localhost:7777>. You do not need Node or Python.

## Connect a model

Without a key, agents use an offline demo model. It follows a few rules so that you can try the dashboard ("What is 12 * 7?" uses a tool, for example), but it is not a language model.

For Claude, the default:

```sh
ant auth login   # or set ANTHROPIC_API_KEY, ant CLI: https://platform.claude.com/docs/en/cli-sdks-libraries/cli/quickstart
```

For other providers, copy `.env.example` to `.env` and fill in a key. OpenAI, OpenRouter, Groq, Google, Mistral, DeepSeek, xAI, Ollama and any server with an OpenAI-compatible API work. Restart Chronos after a change.

Two things to know about the default model, `claude-opus-5-6`:

- Anthropic requires 30-day data retention for it. An organization with zero data retention should set `CHRONOS_MODEL=anthropic:claude-opus-5-5`.
- Server-side fallbacks are on. If a safety check declines a request, Anthropic may answer it with another Claude model.

## Options

| Option | Environment | Default | |
|---|---|---|---|
| `--port` | `CHRONOS_PORT` | `7777` | Port of the dashboard and the API |
| `--host` | `CHRONOS_HOST` | `127.0.0.1` | Anything else also needs `CHRONOS_KEY` |
| `--data` | `CHRONOS_DATA` | `chronos-data` | Database and workspace folder |
| `--no-open` | `CHRONOS_NO_OPEN` | off | Do not open the browser |
| `--empty` | | off | Skip the example agents on first launch |

Pass options after the script, such as `./run.sh --port 8080`. To start over, stop Chronos and delete `chronos-data`.

## What is in it

- **Agents** with instructions, a model, tools, memory and searchable documents.
- **Teams** that coordinate, route or broadcast work to their members.
- **Workflows** with steps, parallel steps, conditions and loops.
- **Approvals.** A run stops before it writes or deletes a file or runs a command. It continues from the same place after your answer, even after a restart.
- **Goals and tasks** that agents carry out and you review.
- **Schedules**, sessions, traces, metrics and four kinds of evaluation.

The tools are a calculator, a clock, a web page reader, workspace files, a shell and the goal board.

## Safety

- Chronos listens only on your computer unless you change `--host`, and it refuses requests that come from other websites.
- File tools cannot leave `chronos-data/workspace`. The shell tool starts there but is **not** contained: an approved command runs with your own rights, so read it before you approve it. It does not get your provider keys.
- Provider keys are read from the environment. They are not stored in the database or shown in the dashboard. Chronos sends no usage data.
- With `CHRONOS_KEY` set, the connection is still plain HTTP. Put a proxy with TLS in front before you use it over a network you do not trust.

## Not included

Vector databases and embeddings (search is by keyword), MCP, A2A, user roles and service accounts, databases other than SQLite, PDF and Word files, images and audio, and ready-made integrations such as Slack.

## Work on it

```sh
cargo test
cargo clippy --all-targets
```

| | |
|---|---|
| `src/api/` | HTTP routes, request checks and the built-in dashboard files |
| `src/engine.rs` | How agents, teams and workflows run, pause and continue |
| `src/models/` | Claude, OpenAI-compatible providers and the demo model |
| `src/config.rs` | What an agent, team or workflow is made of |
| `src/tools.rs`, `src/knowledge.rs` | Tools and document search |
| `src/goals.rs`, `src/scheduler.rs`, `src/evals.rs`, `src/trace.rs` | The features of those names |
| `ui/` | The dashboard: plain HTML, CSS and JavaScript, built into the program |

The API can be called directly:

```sh
curl http://localhost:7777/agents/assistant/runs -F message="What is 12 * 7?" -F stream=false
```

## License

Apache 2.0. Keep the files `LICENSE` and `NOTICE` when you share Chronos.
