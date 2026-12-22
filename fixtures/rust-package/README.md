# A program in `.in` that draws with Inuit

`render.in` depends on `inuit-abi`, the C interface of the core of
[Inuit](https://github.com/softwarecorporation/inuit), at the revision that
`inauguration.package` pins. It calls `inuit_render` and draws a field survey
into a buffer of pixels. No other function of Inuit is called, and `in`
itself links nothing of Inuit.

`scripts/check-rust-package-inuit.sh` builds the program, draws the screen with
the `inuit` program of the same revision, and requires that every pixel is the
same.

`Survey.crepus` and `context.json` define a screen written for this package test.
The template binds the station header and status, iterates over numbered
samples, then renders a separate list of dispatches with their JSON payloads.

Both renderers use `examples/fonts/Geist-Regular.ttf` from the pinned checkout.
The C interface uses one face at weight 400. With a variable font the CLI would
select additional weights for the same screen.
