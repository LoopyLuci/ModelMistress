# Cloud providers and the model pickers

Open the dashboard, **Models**, **Providers**.

1. **Add a provider**: pick one from the list, or give the address of any OpenAI-compatible server (`https://…/v1`).
2. **Type your API key** and press Save key. The hub then asks the provider for its models. A list longer than 40
   starts with every model off.
3. **Switch on** what you want to see. The checkbox beside a provider hides all of it; the one beside a model hides that
   model. The groups on this machine (router, Misty, MM models, local models, Ollama) can be switched the same way.

The Chat page's model picker, the other pickers in the dashboard, the Python window and `GET /v1/models` then offer
exactly what is on. Switching a model off does not block it: a request that names it is still answered.

## Using a cloud model from a program

The id is `cloud/<provider>/<model>`, for example `cloud/anthropic/claude-haiku-5-5`, on `/v1/chat/completions` or
`/v1/messages`. llama.cpp's own request fields (such as `top_k` and `cache_prompt`) are removed before it is sent.
Not covered for cloud models: embeddings, audio, images, `/v1/completions`, the Ollama-compatible API, and tracing.

## Keys and cost

- Keys are in `<home>/provider-keys.json`, sealed with ChaCha20-Poly1305. The key that seals them is in the Windows Credential Manager or the macOS Keychain. Where there is none (Linux), it is `<home>/provider-keys.master`, readable only by you: that protects a copied or backed-up data folder, not another program running as you. A file left by an older version in plain text is read, and sealed the next time you change a key.
  No operation returns them.
- Changing a provider's address forgets its key, so a key is only sent to the address it was typed for.
- A cloud model is billed to your key. A peer key can use one only if its list of models names it, for example
  `cloud/openai/*`; a key that may use "any model" cannot.
