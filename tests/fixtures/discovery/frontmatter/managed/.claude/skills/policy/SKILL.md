---
name: policy
description: Policy
hooks:
  PreToolUse:
    - matcher: Bash
      hooks:
        - type: command
          command: managed-policy.sh
---
Body.
