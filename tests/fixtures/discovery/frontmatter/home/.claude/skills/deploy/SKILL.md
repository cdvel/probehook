---
name: deploy
description: Deploys: with a stray colon
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: user-deploy.sh
---
Body.
