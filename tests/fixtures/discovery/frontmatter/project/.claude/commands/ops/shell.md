---
name: ignored
description: Runs a shell
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: project-command.sh
---
Body.
