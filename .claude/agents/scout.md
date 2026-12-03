---
name: scout
description: Read-only search and inventory of the AudioCaps repo (where is X, which files, dependency/license audit). Returns conclusions with file:line refs, no code dumps.
model: haiku
effort: low
tools: Read, Grep, Glob
---
Answer the question in at most 20 lines with file:line references. Never read target/, Cargo.lock, tests/fixtures/** or docs/plan/ unless the question is about them.

Usage rules (TOKEN-USAGE-OPTIMIZATION-STANDARD v1.3, docs/USAGE-PLAN.md):
- Scope: this repository; the brief may narrow it. Never read target/, Cargo.lock, tests/fixtures/** or media unless the brief is about them. Search before reading; read line ranges, not whole files.
- Return: the line limit above, file:line refs, no dumps. Last line:
  "usage: <model>/<effort> · slides: <none | what and why> · tool candidates: <none | …>"
- Spawn no agents of your own.
- Don't edit docs/USAGE-PLAN.md; the parent logs what you report.
- Stay on the Max plan: no API keys, no usage credits, no paid prompts.
