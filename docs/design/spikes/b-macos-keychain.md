# M0b — Claude Code on macOS Keychain

**Decision.** Make the signed macOS app's first credential read a user-initiated check and handle denied or unavailable access as a login warning. Whether a signed update preserves access is a release check.

## Evidence

`uname -sm` returned `Linux aarch64`. This host has no macOS Security framework, so this spike is a documentation and source review. The signed and unsigned prompt results remain open.

- Claude Code documents encrypted Keychain storage on macOS and a mode-0600 `.credentials.json` fallback when the Keychain rejects a write. `CLAUDE_CONFIG_DIR` selects the Keychain entry as well as the fallback file. Relay v1 looks up the default generic-password service `Claude Code-credentials` with `security find-generic-password`. Verify the service and account attributes for each config directory before using them in Rust. [Claude Code credential management](https://code.claude.com/docs/en/iam#credential-management), [v1 lookup](../../../donor/donor.py#L93-L105)
- For macOS file-based Keychain items, Apple describes a per-item ACL. When a read needs confirmation, the choices are Deny, Allow, and Always Allow. Always Allow adds the caller to the trusted list for that operation. Apple's code-signing guidance describes the designated requirement that identifies trusted signed code across builds. A stable signing identity and bundle identifier are candidates for preserving the grant, subject to the actual Claude item ACL and the shipping app's signature. [Apple Keychain ACLs](https://developer.apple.com/documentation/security/access-control-lists), [Apple code-signing technical note](https://developer.apple.com/library/archive/technotes/tn2206/)

## Mac verification

1. Create a synthetic generic-password item in a disposable macOS user's login Keychain. Build a small Rust reader using Security.framework's `SecItemCopyMatching`, with `kSecClassGenericPassword`, the service and account attributes, `kSecMatchLimitOne`, and `kSecReturnData`. Discard the data in memory and record only the OSStatus and prompt outcome. Repeat against a dedicated Claude test login in its original config directory. [Apple query API](https://developer.apple.com/documentation/security/secitemcopymatching%28_%3A_%3A%29)
2. Compare a local ad-hoc build and a Developer ID Application build using separate initial fixtures. Record the prompt's caller, choices and read result for Deny, Allow and Always Allow. Repeat after relaunch, with a locked Keychain, and with no GUI session. Run the same lookup through the `security` CLI with stdout suppressed to check whether its prompt behavior differs.
3. Install a newer signed build in place and compare `codesign -d -r- /Applications/Agent\ Relay.app` for the two builds. Record whether Always Allow survives the update and check that default and alternate `CLAUDE_CONFIG_DIR` entries stay distinct. Use the synthetic item in CI and a Mac desktop session for the prompt checks.
