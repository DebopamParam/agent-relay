# Compliance issues

This is the list for the manager and CTO decision. It is not legal advice. Check every point against the provider's current terms and with legal before anything goes past the demo.

## The issues

1. **Account sharing.** OpenAI's terms say you may not share your account credentials or make your account available to anyone else. Anthropic's consumer terms for Claude Pro and Max say the same. A donor's login answering another person's requests is that, even when the login itself never leaves the donor device.

2. **Usage-limit circumvention.** The terms forbid circumventing rate limits or restrictions. Moving a session to the next donor when one runs out is a way to get more usage than one seat allows.

3. **Personal plans used for company work.** ChatGPT Plus and Pro, and Claude Pro and Max, are individual plans. Business and Enterprise seats come with admin controls, data-use commitments, and terms written for organizations. Company code sent through someone's personal plan gets none of those.

4. **Subscription logins used outside their own app.** For Codex, the donor calls the endpoint the Codex CLI uses with a ChatGPT login. It is not a documented public API, carries no compatibility promise, and its terms of use are the consumer ones. For Claude Code, the donor sends Claude Code's own requests to the Anthropic API with the Claude subscription's OAuth token. Anthropic offers that login for Claude Code itself; using it to serve requests for someone else is outside the supported path. Developers building on Claude are expected to use API keys. The relay only accepts requests from the two real CLIs, each limited to its own provider's models, but that does not change the terms question.

5. **Company data flows through third devices.** Prompts, source code, and tool output pass through the gateway and the donor's machine. That needs to fit the company's data-handling policy, any customer contracts or DPAs that restrict where code goes, and the provider data-use settings of the donor's account, which the company does not control.

6. **No audit or retention controls.** A real deployment needs to answer who sent what, through whose account, and when. The demo keeps only counts, on purpose.

7. **Liability for the donor.** The donor's account carries the risk of suspension and is responsible for everything sent through it. Consent from donors would need to be explicit and revocable.

8. **Regional and export rules.** The provider's service availability and export controls follow the account that makes the call. Routing a consumer in one place through a donor in another can cross those lines.

## What this means for the decision

| Path | Fits the terms | Notes |
| --- | --- | --- |
| **Stop at the demo.** | Yes | Nothing runs past the meeting. |
| **Pilot on company API accounts.** | Yes | Same gateway, same sticky routing and per-user budgets, but each request is billed to the company's own OpenAI or Anthropic API key with business data terms. Codex and Claude Code both support API keys and custom endpoints, so consumers keep separate profiles. |
| **Pursue pooled subscriptions.** | No, unless OpenAI and Anthropic agree in writing | Needs explicit written permission from each provider before any real use. Without it, every point above applies. |
