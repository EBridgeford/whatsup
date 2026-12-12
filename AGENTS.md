# whatsup: rules for every agent

## No backwards compatibility. Fall forward only.

This rule comes from the project owner and overrides any habit, reference project or
default that points the other way:

> This project should have no steps taken to ensure backwards compatibility. During this
> stage it has no users, data does not need to work even between commits, we only fall
> forward. This is to prevent cruft from accumulating early on in the process when it
> serves no value. Only when I say so, and only after that, do we concern ourselves with
> backwards compatibility.

The owner has not said so. Until they do, in this repo:

- Change schemas, file formats, config, CLI flags, MCP tool names and Rust APIs in place.
  Update every caller in the same change and delete the old form.
- Write no migrations, version ladders, upgrade paths, compatibility shims, deprecated
  aliases, legacy fallbacks, or parsers that also accept an older shape.
- Data written by an earlier commit does not have to load. Deleting the local database
  and syncing again is the supported way across a change.
- Do not keep code, fields, flags or tests "in case something still uses it". Nothing does.
- Do not copy compatibility handling from reference projects such as crypt.
- If a task seems to need backwards compatibility, stop and report it. Do not add it.

This applies to every agent, subagent and worker, in every worktree, for every change.