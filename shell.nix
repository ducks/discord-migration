{ pkgs ? import (import ./nixpkgs.nix) {} }:
pkgs.mkShell {
  packages = with pkgs; [ cargo rustc rustfmt clippy (ruby.withPackages (ps: [ ps.sqlite3 ])) (python3.withPackages (ps: [ ps.jsonschema ])) gnumake git time pkg-config openssl sqlite minio nodejs playwright-test nodePackages.prettier ];
  PLAYWRIGHT_BROWSERS_PATH = "${pkgs.playwright-driver.browsers}";
  NODE_PATH = "${pkgs.playwright-test}/lib/node_modules";
}
