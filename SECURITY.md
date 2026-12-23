# Security

Use [GitHub private reporting](https://github.com/jdot-dev/rattleroute/security/advisories/new) for vulnerabilities. Include the commit, platform, checker mode and a reproduction using a temporary ledger and a mock provider. Remove credentials, model prompts, reply text and private filesystem paths. Fixes target `main`.

## Deployment assumptions

- Run under a trusted, unprivileged account on Linux. Keep the listener on loopback. Do not expose it through a public proxy. Verify the listener before sending a client key. Other processes under the same account can be a threat.
- Give clients a distinct bearer secret. A client can consume every remaining attempt on its listener. Only the gateway needs the provider key. The server sends accepted prompts to OpenRouter and its selected provider. Use only data cleared for that destination.
- Only grant [MCP access](docs/operations.md#use-an-mcp-client) to a host trusted with the listener’s allowance. Keep provider credentials out of the host and its child process. Require approval for data leaving the machine and disable automatic retries.
- Use a private local filesystem with reliable locking and sync. Protect the ledger and its parent from replacement, rollback and copying. Keep one authoritative ledger per allowance. Multiple ledgers, old snapshots and direct provider calls can all exceed the intended aggregate limit.
- The provider controls prices, usage records and billing. The gateway checks what it can observe and can withhold a response after a POST. It cannot undo a request or a charge. Keep separate account controls and reconcile ambiguous attempts.
- Only enable [Rattle](rattle/README.md) with a trusted, independently verified native executable. The checker runs as the gateway user. A matching digest establishes which bytes ran only under the protected storage and host assumptions.

For a pending debit or journal failure, stop the lane and follow [the recovery steps](docs/operations.md#when-a-request-fails). Never send credentials or raw provider records in a public issue.
