---
name: helper
description: Helps
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: plugin-helper.sh
---
Body.
