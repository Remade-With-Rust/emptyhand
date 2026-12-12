# Third-party notices

Emptyhand is a Rust port of Freehand. It reuses Freehand's design, its model-visible text (the system prompt, the
bash tool's description, harness notes, the compaction prompts; `crates/emptyhand-core/text/`), its default
configuration and price table, the structure of its runtime, and its web interface: the page in
`crates/emptyhand-web` is Freehand's `web/` rewritten in Rust (Dioxus), and its stylesheets
(`crates/emptyhand-web/public/{app,workbench,panels,file-icons}.css`) are Freehand's. Freehand's logo, lettering and
name are not used. Those portions are:

## Freehand

- Source: https://github.com/microsoft/FreeHand, ported from v0.1.5 (commit 50ffa8842478ff61982d1b2b543fe8486412566c)
- License: MIT

```text
MIT License

Copyright (c) Microsoft Corporation.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## pi-mono (through Freehand)

Freehand's context compaction (`runtime/compaction.py`), which Emptyhand ports in `crates/emptyhand-core/src/compaction.rs`,
is adapted from pi-mono (https://github.com/badlogic/pi-mono). Freehand's notice for it, reproduced:

## 5. pi-mono (`@earendil-works/pi-coding-agent`, `@earendil-works/pi-ai`)

- **Used in:** `src/freehand/runtime/compaction.py` (optional automatic context compaction, off by default)
- **Source:** https://github.com/badlogic/pi-mono — `packages/coding-agent/src/core/compaction/compaction.ts`,
  `packages/coding-agent/src/core/compaction/utils.ts`, `packages/coding-agent/src/core/messages.ts` and
  `packages/ai/src/utils/overflow.ts`
- **Changes:** Rewritten in Python for Freehand's provider-neutral message items. Derived parts include the summary
  prefix and suffix, the default reserve and keep-recent token budgets, the cut-point selection, the character-based
  token estimate, the conversation serialization and summarization prompts, and the context-overflow error patterns.
- **License:** MIT License

```text
MIT License

Copyright (c) 2026 Earendil Inc.

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```

## models.dev catalog data (through Freehand)

`crates/emptyhand-session/src/model-metadata.json` is Freehand's bundled model table (context windows, output limits,
input kinds, reasoning efforts per service), built by Freehand from the models.dev catalog
(https://models.dev/api.json, https://github.com/sst/models.dev), MIT licensed. `emptyhand models --sync` reads the
same catalog at run time.

## @pierre/trees and Lucide (through Freehand)

The coloured file-type icons of the page (`crates/emptyhand-web/src/file-icons.json`, converted from Freehand's
`web/file-icons.js`) and their colours (`file-icons.css`) are derived from @pierre/trees 1.0.0 (Apache License 2.0,
Copyright 2025 Pierre Computer Company), with three document icons from Lucide (ISC License, Copyright (c) Lucide
Contributors). The licence texts are in `crates/emptyhand-web/file-icons.LICENSE`.
