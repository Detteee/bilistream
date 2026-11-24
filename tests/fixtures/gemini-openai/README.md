# Google OpenAI compatibility fixtures

Evidence fetched on 2026-11-04 from the official documentation:

- <https://ai.google.dev/gemini-api/docs/openai>
- <https://ai.google.dev/gemini-api/docs/thought-signatures>
- <https://ai.google.dev/gemini-api/docs/thought-signatures?generate-content=true#openai>

The OpenAI compatibility page's examples use the base URL
`https://generativelanguage.googleapis.com/v1beta/openai/`, bearer
authentication, and `chat.completions.create`. Its text, image, and function
examples name `gemini-3.8-flash`. The image example uses a `user` content array
with a text part and an `image_url` part whose URL is a base64 data URI.
Function declarations use `type: "function"` and the usual `function` object.
Structured output is documented through OpenAI response formats.

The page's reasoning table lists `minimal`, `low`, `medium`, and `high` for
the Gemini 3 Flash family. Its explicit example selects
`reasoning_effort: "low"`. Omitting the field uses the model's default;
it does not turn thinking off. The page limits `reasoning_effort: "none"`
to Gemini 2.5 models other than Pro. The preset therefore does not advertise
a generic `off` or `max` setting. Operators can still enter model capabilities
in the existing per-model list.

Executable fixtures live with the existing loopback relay tests:

- `src/notify/llm/complete.rs`: `google_compat_examples_use_chat_shapes_and_model_scoped_efforts`
  exercises text, image, and the independent JSON judge through local HTTP;
  it checks bearer auth, endpoint shape, and selected/omitted/explicit-none
  reasoning fields.
- `chat_tool_batches_preserve_raw_metadata_and_answer_every_call` exercises
  function results and final text, with the original assistant object and
  all call arguments preserved. Its `vendor_metadata`, `signature`, and
  token fields are **synthetic unknown metadata**, not captured Google
  fields. The fetched thought-signature pages did not establish an OpenAI
  response field layout. The implementation preserves unknown fields rather
  than guessing their names.
- `protocol_fallback_transfers_evidence_without_old_tool_envelopes` proves
  native reasoning/signatures/call ids remain in their route attempt.
- `src/notify/worker/tests/llm.rs` verifies group, C2C, and live-caption
  hybrid/direct image routing with counted local downloads.

All keys, images, answers, and opaque values in these tests are synthetic.
Tests contact loopback servers only. They establish wire compatibility with
the documented request shapes and bounded local behavior, not live Google
acceptance or a verified signature response sample. Native Gemini
`generateContent` is a separate future task.

Reply-selection migration: legacy configurations with only `model` still
resolve the first matching catalog id. That resolved provider now receives
the first request; previously runtime routing could start with an earlier
provider card despite a later-card selection. Explicit provider/model pairs
remain saved when their catalog entry or key disappears. The dedicated
Image View pair is excluded from text fallback unless it was explicitly
selected for both roles.
