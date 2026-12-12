---
name: write-a-tool
description: Use when the owner asks for a new tool, or a job needs a command the built-in tools do not cover and a small named command with typed arguments would do it safely every time.
tools: tool_find, tool_save, tool_use, shell_run, skill_find
---
A user tool is a declared command: a name, a JSON schema for its arguments and an argument template. It runs without a shell and always needs the owner's approval for the exec class, so design it small and safe.

Before you write one:
- Call `tool_find` with the job in a few words; reuse what exists.
- Try the command once with `shell_run` (if allowed) to see what it prints and which arguments matter.

How to design it:
1. One tool, one job. A tool that does three things is three tools.
2. name: lowercase words joined by underscores (`git_branch`); it must not match a built-in tool.
3. description: what it returns and when to call it, in 15 to 300 characters.
4. parameters: an object schema. Every property has a `type` (string, integer, number or boolean) and a `description` that says what to put there with an example. List the ones that must be given in `required`. Fewer arguments are better; give each optional one a clear meaning when absent.
5. program and args: `program` is the one program (no shell, no pipes, no `sh -c`). `args` is the list of arguments; write `{name}` where an argument goes, one placeholder per element. A value that starts with `-` is refused, so a caller cannot smuggle in an option. An optional argument that is not given drops its element. Put fixed switches in as plain elements.
6. Prefer read-only commands. Do not build a tool that deletes, uploads or changes settings unless the owner asked for exactly that, and then say so in the description.

Then call `tool_save` with `dry_run: true` and a `sample` (example arguments): it lists every problem and shows the exact command it would run. Fix and repeat until clean, save without `dry_run`, then try it once with `tool_use`. Tell the owner the tool's name, the command it runs and that it needs the exec class turned on.
