# Misty training: design notes (not built)

Status: nothing trains a model yet. Teach-by-report facts (with optional pictures) and the
JSON-lines export that includes them exist; see [DESIGN.md](DESIGN.md) section 4.4a. This note lists
the decisions a training pipeline needs before any code is written.

## What exists now

- Facts: a label, a statement, and an optional picture. Mirage describes the picture when it is
  installed. Facts stay on this machine. Forgetting a fact removes its picture.
- Export: `misty.training.export` writes JSON lines from ratings and facts.
- Peers never receive facts. A peer is not offered the `learn` class, and gets none of what the owner taught.

## Decisions the owner needs to make

1. **What the first trained model is.**
   - (a) The visual description step, trained on owner-confirmed facts and pictures.
   - (b) The routing and answer behaviour, trained on ratings and corrections.
   - (c) A custom Misty model trained on all interactions.
   - Recommendation: (a) first. It is the smallest, and it uses the data you already teach her.
2. **Consent for other models' interactions.** Replies from local models can be used, but only after you
   decide that. Data from paired devices needs explicit per-device opt-in and a visible list of what each device sent.
3. **Where training runs and where the data sits.** Recommendation: local only at first. Paired-device
   collection comes last, after the consent screens exist.
4. **Forget must reach training data.** Before any training starts, forgetting a fact has to remove every
   example built from it, and any model trained on it has to be retired or retrained.
5. **What counts as ground truth.** Recommendation: train only on facts you state and on corrections you
   rate. Model outputs are never labels.

## Proposed build order, after the decisions

1. Build a dataset from facts and pictures only. Each example carries the id of its source fact, so Forget can remove it.
2. Add a dry-run export with a review screen before anything trains.
3. Run a local fine-tune of the visual description step behind a switch. Keep the previous model so you can roll back.
4. Evaluate on facts held out from training. Promote the new model only if it does better.
5. Paired devices last, after consent.

## Open questions

- Training library and hardware. The hub builds for an AMD gfx1100 GPU with ROCm and Vulkan, so the
  choice has to work there.
- The format of the custom model, and how it is loaded next to the existing models.
