# @envsift/report-ui

The viewer for `envsift report`. It builds one self-contained file,
`dist/report.html`, with all scripts and styles inlined. The page makes no
network requests and has no analytics.

The CLI embeds a report as JSON before the last `</body>`:

```html
<script type="application/json" id="envsift-report">
  { "schemaVersion": 2, ... }
</script>
```

Version 1 files open too. Everything version 2 added is optional: a missing
field means unknown, and the part that would show it is left out.

Escape every `<` in the JSON as `<` so the data cannot close the script
element. Without embedded data the page shows a drop zone for a report JSON
file. A `#data=` fragment (base64url of deflate-raw JSON) also works.

Reports hold variable names, value shapes and salted fingerprints. The viewer
never shows values.

A report can come from anyone, so a command in it gets a copy button only when
`src/command.ts` knows it and no shell can read more into it.

The components are exported from `src/index.ts`. `apps/web` reuses them on
`/report`.

```sh
vp exec turbo run build --filter=@envsift/report-ui
```
