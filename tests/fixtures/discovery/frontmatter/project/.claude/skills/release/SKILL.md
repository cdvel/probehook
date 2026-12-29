---
name: release
description: Releases
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: project-release.sh
---
Body.
