# Documentation

Start with the [project README](../README.md) for features and shortcuts.
These documents describe the current version. What changed in each version,
and what to do when upgrading, is in the [changelog](../CHANGELOG.md).

- [Deploy on a VPS](deployment.md): build, configuration, systemd service,
  and Cloudflare access.
- [Troubleshooting](troubleshooting.md): where to find errors and what to
  check for each symptom.
- [HTTP and WebSocket API](api.md): requests, responses, the page's
  WebSocket, and limits for scripts or frontend changes.
- [Conversation view](chat.md): the experimental chat view, its gateway, what
  it stores, and how to add an agent.
- [ACP sessions](acp.md): agents that speak the Agent Client Protocol, as a
  conversation without a terminal.
- [Releases and site maintenance](releasing.md): GitHub setup, CI binaries, Pages,
  and release publishing.
- [Terminal daemon protocol](protocol.md): communication between codeenv and
  `ptyd`, for work on the terminal code.
- [Tests and coverage](testing.md): tested behavior, local commands,
  and remaining gaps.

Use [config.example.toml](../config.example.toml) and [deploy/](../deploy/)
as templates. Replace user names, domains, and identifiers before installing
them.
