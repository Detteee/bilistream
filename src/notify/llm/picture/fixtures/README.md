The small lossless GIF and WebP fixtures have 64×48 solid frames. Source frame
`i` is RGB `(10 + 8*i, 40, 160)`, so JPEG contact-sheet tile colours identify
the source frame without depending on sampler internals.

Uniform fixtures use 100ms delays. `zero6` uses six zero delays. `uneven6` uses
100, 10, 10, 10, 1000, 10ms. Single-frame WebP is static. Fixtures were encoded
with Pillow 13.0.0 using `save_all=True`, `loop=0`, `lossless=True`,
`optimize=False`, and `disposal=2`. Runtime tests need no Python or Pillow.

`disposal3` moves a red, blue, then green rectangle across a transparent canvas,
clearing the previous rectangle. The WebP VP8X alpha flag is explicitly set to
preserve transparent canvas outside the encoded subframes. `corrupt6` damages
only the last frame's compressed-data signature / GIF code-size byte while
retaining the container structure and first five valid frames.
