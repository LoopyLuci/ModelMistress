# Connect software, phones and chat bots

The **Connect software** tab on Models gives the addresses and snippets for other software, the phones and other
ModelMistress devices a model can be sent to, and the chat bots. Nothing here is answered until you allow someone.

**Status.** The screens and the hub's settings are tested. Not yet tried: a real Telegram or Discord bot, a real transfer
to a phone, and a model answer through a bot. The Discord module is not compiled yet (see the CHANGELOG).

## Other software

Make a key for the software's name. The key is shown once, so copy it then. Choose the model and copy the snippet for the
tool: the OpenAI-compatible `/v1` address, the Ollama-compatible `/api` address, OpenCode, Continue, Hermes Agent, OpenClaw,
or environment variables. A key can chat with the models; it cannot load or delete one. That stays with the owner.

## Phones and other devices

1. On the phone, turn on its network server and note its key.
2. Under **Phones and other devices**, add the device with its address and key, then **Save devices**.
3. **Check** asks the device whether it answers. Check is available once the device is saved.
4. On Models, Installed, open a model's **Send to phone...** and choose the device. The transfer shows at the top of the
   page with its progress, and **Stop** cancels it.

Only `.gguf` files the hub holds are sent. Ollama models, models split into parts, and other files are not offered.

**Port clash.** The phone's network server and the ModelMistress Router app both default to port 8080. While the Router
runs, the phone's server cannot bind 8080 and must use another port (set it in the phone app, and use the same port in
the device's address here). Until the owner decides the default, check which app holds the port before you start a server.

## A Telegram bot

1. In Telegram, message @BotFather, send `/newbot`, and copy the token it gives you.
2. Under **Chat bots**, add a bot, choose the service Telegram, paste the token, and **Check token**. The check tests the token
   you typed, so you can check before you save.
3. Send the bot a message from the chat you want to allow. It replies with that chat's id. Put the id under
   **Chats allowed** (a group has a negative id), turn the bot **On**, and **Save bots**.
4. `/reset` starts a new conversation. Conversations are kept in memory, so restarting the hub forgets them.

## A Discord bot

1. In the Discord developer portal, create an application, add a bot, and reset its token to copy it.
2. On the bot's page, turn on the **Message Content** intent. Without it a server message has no text.
3. Invite the bot to a server, with the `bot` scope and the permissions to read and send messages.
4. In ModelMistress, add a bot, choose the service Discord, paste the token, and **Check token**.
5. Under **People allowed**, add your own user id (Discord's Developer Mode copies it). Turn the bot **On** and **Save bots**.

A direct message to the bot is answered. In a server, the bot answers only a message that mentions it.

## Each bot's settings

Every bot has its own settings, and **Save bots** applies them all. A bot that is on restarts when its settings change.

- **Token.** A saved token is never shown: the field stays empty and says it is saved. Type a token to replace it, use
  **Show token** to check what you typed, and **Remove saved token** to delete it when you save. A bot that is on needs a token.
- **Name.** Renaming a saved bot keeps its token.
- **Allowed.** The chat ids (Telegram) or user ids (Discord) that may talk to the bot. Someone not on the list is told their id.
- **Model.** The router's choice (Auto), or one of the hub's chat models. A model the hub no longer has stays in the list,
  marked, so the setting is not lost.
- **Messages remembered.** How many messages of each conversation the model sees, from 2 to 200; the default is 20. A question
  and its answer are two messages.
- **Instructions.** Optional. They are sent to the model at the start of every conversation, and are not kept in the history.
- **Status.** The line under the name says whether the bot runs, how many messages it answered and refused, and the last
  error its service gave (for example, a token the service refused).
- **Remove this bot** asks first when the bot is saved, and its token is removed when you save bots.

## Where the secrets are

Tokens and keys are kept in the hub's settings on this machine. The settings screen shows them as `(set)`. A token or key
never appears in an error message or in the hub's answers.

## Pair a phone with a phrase or a QR code

`mm-overlay serve` (see `overlay/README.md`) pairs a phone in one step. In its console type `pair phone`. It makes a hub key for
the phone, starts a pairing mailbox on this computer's network address (TLS, with a certificate whose fingerprint travels in
the QR code), and prints a phrase such as `4217-absurd-aftermath-acme` and the QR text. On the phone, open Models, then
"Pair with a phrase or QR code": scan the code, or type the phrase and, for a typed phrase only, the mailbox line the
desktop printed (`wss://host:port#fingerprint`). The desktop then sends the phone its invite and key. The phone and the
desktop must reach each other for the mailbox. Afterwards the phone needs a way to the desktop's overlay node: a relay
(below), or a direct address given to `mm-overlay serve` with `--listen`. A phrase works once and for 5 minutes. Revoke
the key with `model-mistress keys revoke` if a phone is lost.

**The relay.** Pairing from the window or the dashboard opens no port on this computer, so set `overlay_relays` first: one
or more `host:port` of a Transferd relay (`relayd`, UDP) that this computer and the phone can both reach. Without it
`pairing.start` is refused, because the phone could never connect. A relay on a private network such as a VPN works only
while the phone is on that network; to connect from anywhere the relay needs a public address. The relay sees only
encrypted datagrams. By default it takes 300 datagrams per 30 seconds from one address: raise `RELAYD_RATE_PER_30S` if
replies stall. After pairing, the app asks to be restarted so that it registers on the relay. Once a phone has paired,
the hub starts `mm-overlay` by itself each time the hub starts.

**Relay version.** Run a relay built from TransferDaemon `839bd86` or later. An older one can refuse a phone or hub for
up to a minute or so at a time. A relay also drops datagrams from an address that passes its rate limit
(`RELAYD_RATE_PER_30S`), which can make a check time out; try again, or raise the limit.

The QR text is the same format the Transferd desktop app uses. The native window (Connect phone) and the dashboard (Models,
Connect software, Pair a phone) run all of this for you and draw the QR image. The dashboard asks the hub, which runs
`mm-overlay serve` itself: set `overlay_program` in the settings to the path of `mm-overlay` (default: `mm-overlay` next to the
hub's own program). The operations are `pairing.start` (takes only a `name`), `pairing.status` and `pairing.cancel`; they are
owner-only, and no program or argument comes from the request.

To choose the address, port or mailbox the phone pairs with, set `pair_host` (an IP address), `pair_port` (1 to 65535) and `mailbox`
(`wss://host:port#fingerprint`, the fingerprint being 64 hexadecimal characters) in the settings (dashboard Settings, or the native Settings page). Empty means the default: this
computer's address on the local network, any free port, and its own TLS mailbox. A change applies when the next pairing starts,
as does a change to `overlay_relays`.
