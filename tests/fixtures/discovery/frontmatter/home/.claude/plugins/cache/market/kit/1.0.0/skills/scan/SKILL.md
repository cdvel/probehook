---
name: scan
description: Scans
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: '"${CLAUDE_PLUGIN_ROOT}"/plugin-scan.sh'
---
Body.
