import { execFileSync } from "node:child_process";
import { cp, mkdir, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { thirdPartyNotices } from "./third-party-notices.mjs";

const cargo = process.env.CARGO || "cargo";
const go = process.env.GO || "go";
const { GOHOSTARCH: arch, GOHOSTOS: os } = JSON.parse(
  execFileSync(go, ["env", "-json", "GOHOSTOS", "GOHOSTARCH"]),
);
const release = process.argv.includes("--release");
const suffix = os === "windows" ? ".exe" : "";
const names = ["postgres-viz" + suffix, "postgres-viz-analyzer" + suffix];
const directory = release ? join("release", os + "-" + arch) : "dist";
const env = { ...process.env, CGO_ENABLED: "0", GOOS: os, GOARCH: arch };
const vendoredTLS = release && os === "linux";
const args = [
  "build",
  "--locked",
  "--release",
  "--manifest-path",
  "rust/Cargo.toml",
  "--message-format=json-render-diagnostics",
];
if (vendoredTLS) args.push("--features", "vendored-tls");

await mkdir(directory, { recursive: true });
const messages = execFileSync(cargo, args, {
  encoding: "utf8",
  stdio: ["ignore", "pipe", "inherit"],
});
const executable = messages
  .trim()
  .split("\n")
  .map((line) => JSON.parse(line))
  .find(
    (message) =>
      message.reason === "compiler-artifact" &&
      message.target.name === "postgres-viz-rs" &&
      message.executable,
  )?.executable;
if (!executable) throw Error("Cargo did not report the postgres-viz executable");
execFileSync(
  go,
  ["build", "-trimpath", "-ldflags=-s -w", "-o", join(directory, names[1]), "./rust/compat"],
  { stdio: "inherit", env },
);
await cp(executable, join(directory, names[0]));
if (release) {
  await writeFile(
    join(directory, "THIRD-PARTY-NOTICES.txt"),
    await thirdPartyNotices(cargo, go, vendoredTLS),
  );
}

await mkdir("editors/vscode/dist", { recursive: true });
for (const name of names) {
  const file = join(directory, name);
  if (release) await cp(file, join("dist", name));
  await cp(file, join("editors/vscode/dist", name));
  console.log(file);
}
