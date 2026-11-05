# Vendored pstack

A copy of pstack's Claude Code tree (`harness/pstack/claude-code`) from https://github.com/cursor/plugins at commit
`ae5650febf4320793844c12c4adaa937f417f8da` (pstack 0.15.36). Do not edit it here. To update, replace this folder with a
newer copy of that tree, then from `.agents/skills` relink its skills:

```sh
for d in ../plugins/pstack/skills/*/; do ln -sfn "${d%/}" "$(basename "$d")"; done
```

and delete any link left pointing at a skill that no longer exists.
