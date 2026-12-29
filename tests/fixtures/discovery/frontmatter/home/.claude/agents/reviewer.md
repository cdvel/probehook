---
name: reviewer
description: Reviews
hooks:
  Stop:
    - matcher: '*'
      hooks:
        - type: command
          command: user-reviewer.sh
---
Body.
