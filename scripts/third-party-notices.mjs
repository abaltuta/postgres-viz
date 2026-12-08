import { execFileSync } from "node:child_process";
import { readFile, readdir } from "node:fs/promises";
import { dirname, join } from "node:path";

const licenseName = /^(LICENSE|LICENCE|NOTICE|COPYRIGHT|COPYING)([._-]|$)/i;
async function noticesIn(dir, label, extra = []) {
  const files = (await readdir(dir, { withFileTypes: true }))
    .filter((entry) => entry.isFile() && licenseName.test(entry.name))
    .map((entry) => entry.name);
  return Promise.all(
    [...new Set([...files, ...extra])]
      .sort()
      .map(async (file) => `${label} / ${file}\n\n${await readFile(join(dir, file), "utf8")}`),
  );
}

export async function thirdPartyNotices(cargo, go, vendoredTLS) {
  const capture = (tool, args) => execFileSync(tool, args, { encoding: "utf8" }).trim();
  const goRoot = capture(go, ["env", "GOROOT"]);
  const modules = capture(go, [
    "list",
    "-deps",
    "-f",
    "{{with .Module}}{{if not .Main}}{{.Path}}\t{{.Version}}\t{{.Dir}}{{end}}{{end}}",
    "./rust/compat",
  ]);
  const notices = [await readFile(join(goRoot, "LICENSE"), "utf8")];
  notices.push(...(await noticesIn("internal/pgquery", "Go PostgreSQL parser")));
  for (const line of [...new Set(modules.split("\n").filter(Boolean))].sort()) {
    const [module, version, dir] = line.split("\t");
    const extra = module === "github.com/pganalyze/pg_query_go/v6" ? ["parser/COPYRIGHT"] : [];
    notices.push(...(await noticesIn(dir, `${module} ${version}`, extra)));
  }
  const rustc = process.env.RUSTC || "rustc";
  const host = capture(rustc, ["-vV"])
    .split("\n")
    .find((line) => line.startsWith("host: "))
    .slice(6);
  const args = [
    "metadata",
    "--locked",
    "--format-version",
    "1",
    "--manifest-path",
    "rust/Cargo.toml",
    "--filter-platform",
    host,
  ];
  if (vendoredTLS) args.push("--features", "vendored-tls");
  const { packages } = JSON.parse(capture(cargo, args));
  const rustNotices = [];
  for (const pkg of packages.filter((pkg) => pkg.source)) {
    const dir = dirname(pkg.manifest_path);
    const label = `${pkg.name} ${pkg.version} (${pkg.license || "see license file"})`;
    const extra = pkg.license_file ? [pkg.license_file] : [];
    if (pkg.name === "openssl-src") extra.push("openssl/LICENSE.txt");
    const texts = await noticesIn(dir, label, extra);
    if (texts.length === 0) texts.push(label + "\n" + (pkg.repository || pkg.source));
    rustNotices.push(...texts);
    if (pkg.name === "pg_query") {
      // The registry crate omits the Rust wrapper's upstream LICENSE.
      rustNotices.push(
        label +
          "\n" +
          (await readFile(join("scripts", "licenses", `pg_query-${pkg.version}.txt`), "utf8")),
      );
      for (const file of ["protobuf-c/protobuf-c.h", "xxhash/xxhash.h"]) {
        const header = await readFile(join(dir, "libpg_query/vendor", file), "utf8");
        rustNotices.push(file + "\n" + header.slice(0, header.indexOf("*/") + 2));
      }
    }
  }
  const rustDoc = join(capture(rustc, ["--print", "sysroot"]), "share/doc/rust");
  return (
    [
      "Go runtime and analyzer dependencies",
      ...notices,
      "Rust standard library",
      await readFile(join(rustDoc, "COPYRIGHT-library.html"), "utf8"),
      "Rust dependencies",
      ...rustNotices,
    ].join("\n\n") + "\n"
  );
}
