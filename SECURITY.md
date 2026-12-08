# Security Policy

boa-codex is an unofficial, modified build of the OpenAI Codex CLI. It is not an OpenAI
product and OpenAI does not support it.

## Reporting security issues

- **A problem in this fork** (the launch-directory confinement, the network and approval
  prompts, the local-endpoint handling, or anything else described under "What is different
  from upstream" in `README.md`): report it privately through this repository's GitHub
  security advisories ("Security" tab, "Report a vulnerability"). Please do not send it to
  OpenAI; they cannot act on code they did not ship.
- **A problem that also exists in upstream Codex**: report it to OpenAI through their
  [Bugcrowd program](https://bugcrowd.com/engagements/openai), and mention it here too if
  this fork needs the fix.

## How to operate it safely

`README.md` describes what model-driven commands may read, write and reach, what asks first,
and what is not confined (MCP servers, hooks and your own `!` commands).
