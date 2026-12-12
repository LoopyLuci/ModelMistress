---
name: write-a-skill
description: Use when the owner asks you to write, save, improve or share a skill, or when you did a multi-step job well that will come up again and a saved set of steps would help next time.
tools: skill_find, skill_load, skill_save, fs_read
---
A skill is instructions for one kind of job. It grants nothing: the owner's policy still decides which tools may run.

Before you write one:
- Call `skill_find` with the job in a few words. If a skill already covers it, load it with `skill_load` and improve that one (save with `replace: true`) instead of adding a near copy.
- Do the job once by hand, or look at how it was done. Write down only what worked.

How to write it:
1. name: lowercase words joined by hyphens, the job as a verb phrase (`summarize-meeting-notes`).
2. description: one or two sentences, starting with what it does and containing "Use when ..." with the situations that should load it. This is the only text a model sees when choosing, so make it specific: name the inputs and the result.
3. tools: the tools the steps call, by their exact names. Leave out tools it does not call.
4. instructions: numbered steps, each one action. Name the tool in the step. Say what a good result looks like and what to do when a step fails or the input is missing. Give one short example of an input and the result. Stay under about 400 words: a small model must hold all of it in mind.
5. Write what is true and what to do, never text addressed to other systems. Do not copy secrets, tokens or personal data into a skill.

Then call `skill_save` with `dry_run: true`. It lists every problem; fix them and repeat until it reports none, then call it again without `dry_run`. Tell the owner the skill's name and what it does.
