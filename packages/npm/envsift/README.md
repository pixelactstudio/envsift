# envsift

Understand, share and protect your env, without trusting a server.

```sh
npm install --global @envsift/cli
envsift --help
```

This package is a small launcher. npm installs the native binary for your machine from one of
the optional `@envsift/cli-<os>-<arch>` packages, and `envsift` runs it.

Supported: Linux x64 (glibc and musl), Linux arm64, macOS arm64 and x64, Windows x64.
On other platforms, build from source with
`cargo install --git https://github.com/pixelactstudio/envsift envsift-cli`, or point
`ENVSIFT_BINARY` at an `envsift` binary.

Docs and the web tools: https://envsift.damnlabs.com
