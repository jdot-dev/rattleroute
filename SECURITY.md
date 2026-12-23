# Security

Use [GitHub private reporting](https://github.com/jdot-dev/rattleroute/security/advisories/new) for vulnerabilities. Include the commit, platform, checker mode and a reproduction using a temporary ledger and a mock provider. Remove credentials, model prompts, reply text and private filesystem paths. Fixes target `main`.

## Deployment assumptions

- Run under a trusted, unprivileged account on Linux. Keep the listener on loopback. Do not expose it through a public proxy. Verify the listener before sending a client key. Other processes under the same account can be a threat.
- Give clients a distinct bearer secret. A client can consume every remaining attempt on its listener. Only the gateway needs the provider key. Approve the prompt and any tool results for every destination on the route, including fallbacks. A local URL alone cannot prove what the process behind it does. Use `relay` for a forwarding proxy and reserve `local` for a trusted local model.
- Only grant [MCP access](docs/operations.md#use-an-mcp-client) to a host trusted with the listener’s allowance. Keep provider credentials out of the host and its child process. Require approval for data leaving the machine and disable automatic retries.
- Use a private local filesystem with reliable locking and sync. Protect the ledger and its parent from replacement, rollback and copying. Keep one authoritative ledger per allowance. Multiple ledgers, old snapshots and direct provider calls can all exceed the intended aggregate limit.
- The provider controls prices, usage records and billing. The gateway checks what it can observe and can withhold a response after a POST. It cannot undo a request or a charge. Keep separate account controls and reconcile ambiguous attempts.
- Only enable [Rattle](rattle/README.md) with a trusted, independently verified native executable. The checker runs as the gateway user. A matching digest establishes which bytes ran only under the protected storage and host assumptions.

## Named routes

- The listener key covers every enabled alias and exposes account names, model IDs and usage through `/v1/routes`. Use separate listeners, keys and disjoint account budgets for separate trust domains. Keep one state file and a stable account ID for each allowance.
- Only an operator should be able to supply endpoint addresses or provider key references. Use the preset for your account's exact service and region, or verify a custom HTTPS endpoint before passing it a key. The gateway disables redirects, environment proxies and HTTP client retries.
- `--allow-unpriced` permits the configured direct and relay requests, including any allowed fallback. A rate limit or authentication refusal can consume an attempt at more than one provider. A streamed fragment may reach the client before settlement. Wait for `[DONE]` before trusting a complete stream. Treat tool calls as untrusted input. The client must validate arguments and authorize execution.
- Daily and minute limits count local attempts. They do not coordinate with other gateways, rotate or refresh OAuth tokens, or replace provider-side caps. The state checksum detects damage. Anyone who can replace a valid snapshot can roll usage back. See [route recovery](docs/routing.md#recover-a-pending-attempt).

For a pending debit or journal failure on a checked lane, stop the lane and follow [the recovery steps](docs/operations.md#when-a-request-fails). Never send credentials or raw provider records in a public issue.
