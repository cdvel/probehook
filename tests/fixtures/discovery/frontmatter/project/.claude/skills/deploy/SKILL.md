---
name: deploy
description: Deploys
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: project-deploy.sh
---
Body.
