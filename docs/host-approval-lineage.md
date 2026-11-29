# Removing a device from a host

The host lists the approval source beside each credential and paired machine. Local approvals include the startup prompt, the loopback management page and on-machine commands. A browser approved with a fresh passkey assertion names that passkey. A machine introduced by a paired machine names the introducing machine’s agent credential.

Before removing a credential or unpairing a machine, review the credentials, delegations, grants and machines in the confirmation. All approvals below the removed key lose access on this host. A change in the affected list requires a new confirmation. Scripts can confirm the displayed scope with `--yes`. The host applies the removal locally even if the directory or another machine is unreachable. Active work under revoked authority can be interrupted. Session history is preserved.

A legacy delegation retains its recorded parent passkey. A paired machine retains its association with its agent credential. Earlier host versions did not persist the approving key for ordinary enrollments, session grants or machine introductions. The host treats those approvals as local roots. A local grant still ends if its recipient credential is revoked.

Removing a device that introduced several others requires approving those devices again. In the account-chain protocol, revoking the founder invalidates the entire chain.

## Migration choices

Unpairing a machine that was already paired at upgrade revokes its whole credential and all active grants, including session-specific grants. Removing its key directly also ends those grants. The confirmation labels migrated grant epochs whose approval history is unavailable. A later reapproval gets a new epoch.
