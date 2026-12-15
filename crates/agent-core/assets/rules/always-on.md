# Always-on machine

These are steps for a person to run. Nothing here is run by the installer.

1. Use a Linux machine that stays on, with an account of its own for the hub.
2. Build or download the hub and start it with its own home folder: `model-mistress --home <folder> serve`.
3. To keep it running, use the Docker or Kubernetes files of the ModelMistress repository, or your service manager.
4. Keep the hub on a private network. Give each other machine its own key with a quota.
5. Write down what watches the machine and who is told when it stops.

Follow the box rules in `.mm-agent/box.md` on that machine too.
