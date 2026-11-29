# CacheIt in ModelMistress

[CacheIt](https://github.com/LoopyLuci/CacheIt) is the owner's tiered object cache: a daemon (`cacheitd`) that keeps
values in RAM first and on disk second, crash-safe, with TTLs. ModelMistress uses it as a **shortcut**, never as a
dependency: it is off by default, and with it off, or `cacheitd` missing, slow or gone, every request does exactly
what it did before.

**CacheIt runs by itself.** ABP, a service manager or any other program is not needed. `cacheitd` serves a hub on
127.0.0.1 and writes `<cacheit home>/control.json` (`{url, token, pid, ...}`); ModelMistress reads that file and
talks to the hub's byte-level fast path. When nothing answers, ModelMistress can start `cacheitd` itself
(`autostart`). One daemon per home: CacheIt takes a lock on its home, so a second one is refused, not a second store.

## Turn it on

```
cacheit.config.set {"enabled": true}      # REST: POST /v1/cacheit/config/set
cacheit.status                            # is it up, what has it done
```

With `enabled` and `autostart`, the first request that wants the cache starts `cacheitd` if it is not running (at most
once a minute; it needs the program: next to `model-mistress`, on the PATH, or `bin` in the settings). Or start it
yourself: `cacheit.start`, or `cacheit start` from CacheIt's command line.

The settings (`<home>/cacheit.json`):

| setting | default | |
|---|---|---|
| `enabled` | `false` | the master switch |
| `home` | empty | CacheIt's home folder (where `control.json` is); empty: `CACHEIT_HOME`, else CacheIt's own default (`%LOCALAPPDATA%\cacheit`, `~/.local/share/cacheit`) |
| `bin` | empty | the `cacheitd` program |
| `autostart` | `true` | start it when nothing answers |
| `timeout_ms` | `1500` | one request to CacheIt |
| `embeddings`, `embeddings_ttl_s`, `embeddings_max_lookups` | `true`, 30 days, 256 | vectors; a request with more texts than the last skips the lookups |
| `web_fetch`, `web_fetch_ttl_s` | `true`, 300 | pages |

## What is cached

| | key | value | not cached |
|---|---|---|---|
| **Embeddings** (`/v1/embeddings`, Misty's retrieval; namespace `mm.embed`) | hash of the model's identity and the text. The identity is the model's id, its file's size and its file's time, so replacing the file makes new keys | the vector, as `MME1` + length + floats | `ollama/...` models, token-id input, `encoding_format` other than float, `dimensions` |
| **Pages** (Misty's `web_fetch`; namespace `mm.web`) | hash of the URL | the tool's answer | anything but a whole 2xx page; a private or local address is refused before the cache is read |

- Only the texts the cache lacks go to the model, and what comes back is stored. A request the cache can fully answer
  is answered without loading the model (header `x-cache: hit`; a partly cached one says `x-cache: partial 2/5`).
  Peers' model allow-lists are checked first, and a hit counts as a request without tokens.
- The `usage` of a partly cached answer counts only the texts the model embedded.
- A cached vector is the same float32 values the model gave; the JSON text of a hit may differ in digits from a miss
  (a float32 written as a double).
- After changing how a model embeds (pooling, normalisation) with the same file, run `cacheit.clear`.

## The operations

`cacheit.status`, `cacheit.config.get`, `cacheit.config.set`, `cacheit.start`, `cacheit.clear` (also MCP tools and
`/v1/cacheit/...`). They are the owner's: none is in the peer allow-list.

`cacheit.status` says whether the daemon answers (its address, pid and version), what each feature has done since this
hub started (hits, misses, stores, errors, hit rate), CacheIt's own store figures, how often the daemon did not answer
(`trips`), and the last error.

## When CacheIt is not there

One failed request switches the cache off for ten seconds (`resting` in the status), so a dead daemon costs a request
only the first time. A control file that changed (the daemon was restarted) is read again once before giving up.
Nothing is queued and nothing is retried later: a lost store is only a lost shortcut.

## Not done yet

- The Ollama shim's `/api/embed` and the `embeddings.create` operation do not use the cache (they go another way
  through the engine).
- Chat answers are not cached (a repeated request at temperature 0 could be).
- CacheIt has no multi-get: a lookup is one small request per text (pooled, 16 at a time).
