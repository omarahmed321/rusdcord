# Package files

The `*.in` files are templates. The Release workflow fills in `@VERSION@` and the checksums on every `v*` tag, writes the results next to them (`PKGBUILD`, `.SRCINFO`, `*.yaml`) and to `bucket/rusdcord.json`, and attaches them all to the release as `packaging-<version>.tar.gz`.

Downloads from a private repository need a GitHub login, so the AUR, Scoop and winget can only install rusdcord once its releases are public.

## AUR

1. Make an AUR account and add your SSH public key to it.
2. Put your name and email in the `# Maintainer:` line of both `PKGBUILD.in` files.
3. For each package (`rusdcord-bin`, `rusdcord`):
   ```sh
   git clone ssh://aur@aur.archlinux.org/rusdcord-bin.git
   cp packaging/aur/rusdcord-bin/{PKGBUILD,.SRCINFO} rusdcord-bin/
   cd rusdcord-bin && makepkg -si   # test it locally first
   git add PKGBUILD .SRCINFO && git commit -m "rusdcord-bin 0.1.0" && git push
   ```

## Scoop

The bucket is this repository. Users run
`scoop bucket add rusdcord https://github.com/omarahmed321/rusdcord` and then `scoop install rusdcord/rusdcord`.

## winget

Copy the three files in `packaging/winget/` to `manifests/o/OmarAhmed/rusdcord/<version>/` in a fork of microsoft/winget-pkgs, check them with `winget validate`, and open a pull request there.
