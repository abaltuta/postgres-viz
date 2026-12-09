import { execFileSync } from "node:child_process";
import { cp, mkdir, rm, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { thirdPartyNotices } from "./third-party-notices.mjs";

const cargo = process.env.CARGO || "cargo";
const os = process.platform === "win32" ? "windows" : process.platform;
const arch = { x64: "amd64", ia32: "386" }[process.arch] ?? process.arch;
const release = process.argv.includes("--release");
const name = os === "windows" ? "postgres-viz.exe" : "postgres-viz";
const directory = release ? join("release", os + "-" + arch) : "dist";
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
const file = join(directory, name);
await cp(executable, file);
if (release) {
  await writeFile(
    join(directory, "THIRD-PARTY-NOTICES.txt"),
    await thirdPartyNotices(cargo, vendoredTLS),
  );
  await cp(file, join("dist", name));
}

const extension = "editors/vscode/dist";
await mkdir(extension, { recursive: true });
await cp(file, join(extension, name));
await Promise.all(
  [...new Set([directory, "dist", extension])].flatMap((output) =>
    ["postgres-viz-analyzer", "postgres-viz-analyzer.exe"].map((helper) =>
      rm(join(output, helper), { force: true }),
    ),
  ),
);
console.log(file);
