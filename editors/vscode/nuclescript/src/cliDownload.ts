// Resolves the `nucle-cli` binary, used both for `Format Document` and
// for `NucleScript: Run File`. Same three-tier resolution as
// serverDownload.ts (explicit setting -> PATH -> download-and-cache), but
// the download comes from the main NucleOS repo's own release tags
// (`v<version>`) rather than `nucle-lsp-v<extension-version>` --
// nucle-cli ships as part of NucleOS itself and is versioned
// independently of this extension.

import * as vscode from "vscode";
import { downloadAndCacheBinary, isOnPath } from "./download";

const RELEASE_REPO = "VyomKulshrestha/Nucle-OS";
const DEFAULT_CLI_PATH = "nucle-cli";

// Pinned to the newest NucleOS release known to publish nucle-cli
// binaries for every platform (.github/workflows/release.yml). Bump this
// whenever a newer `v*` release ships with an updated nucle-cli, or a
// fresh install downloading it will fail to parse -- or silently
// mis-execute -- any .nsl file using syntax added since the pinned tag.
// v0.1.99 is the NucleOS release paired with extension v0.1.25. It holds a
// run to the effects that the checker reports, warns of stores that may not
// come back and has the codecs YinYangScreened and TernaryScreened. Releases
// before it can delete or lose files, `nucle agent` above all, so do not pin
// one of them again. It is on top of v0.1.95, paired with extension v0.1.24,
// which reads a generic body's `Pool<P>` annotations as each call's profile
// and lets an enum parameter take a second name, v0.1.89, paired with
// extension v0.1.23, which counts closures handed to a call through a
// parameter and holds a let-bound closure that calls its argument to
// ceilings as a literal is held, and v0.1.84, paired with extension
// v0.1.22, which adds
// `confirm synthesis`/`confirm sequencing` ceilings, closures stored in
// enums, `for f in files of pool` loops, warnings from the branch an `if`
// does not take, measured `consensus_vote` rates and the `nuclescript/std`
// package, on top of v0.1.70's handling of closures the checker cannot see
// into and `Fn` parameters without a ceiling, v0.1.65's NucleScript 1.0:
// `decode reads`, generic bodies checked per profile, and effect ceilings
// held to every kind of effect, and
// v0.1.53's closures passed to `Fn(...)` parameters and data-length parity
// strands, v0.1.46's `codec: Hedges` and `storage: silica`, v0.1.35's real
// package imports, pool and recovery-profile arguments and recursion, and
// v0.1.32's pool `storage:` conditions and store `retain:` requirements,
// so a clean extension install
// does not download a CLI that rejects or mis-runs source the bundled
// grammar and language server accept. Publish that runtime release before
// publishing this VSIX. This stays independent of nucle-lsp's
// extension-versioned release tag.
const CLI_RELEASE_TAG = "v0.1.99";

/** The release asset name published for this platform, or `undefined` if
 * none exists (arm64 Linux/Windows) -- caller falls back to asking the
 * user to build it themselves. */
function platformAssetName(): string | undefined {
  const { platform, arch } = process;
  if (platform === "win32" && arch === "x64") return "nucle-cli-windows-x86_64.exe";
  if (platform === "linux" && arch === "x64") return "nucle-cli-linux-x86_64";
  // One asset covers both Mac architectures: Rosetta 2 runs an x86_64
  // binary transparently on Apple Silicon.
  if (platform === "darwin") return "nucle-cli-macos-x86_64";
  return undefined;
}

export async function resolveCliPath(context: vscode.ExtensionContext): Promise<string> {
  const config = vscode.workspace.getConfiguration("nuclescript");
  const configured = config.get<string>("cliPath", DEFAULT_CLI_PATH);

  if (configured !== DEFAULT_CLI_PATH) {
    return configured;
  }
  if (isOnPath(configured)) {
    return configured;
  }

  const assetName = platformAssetName();
  if (!assetName) {
    throw new Error(
      `No prebuilt nucle-cli binary is published for ${process.platform}/${process.arch}. ` +
        `Build it yourself (cargo build -p nucle_cli --release) and set the "nuclescript.cliPath" ` +
        `setting to the binary's path.`,
    );
  }

  const url = `https://github.com/${RELEASE_REPO}/releases/download/${CLI_RELEASE_TAG}/${assetName}`;
  return downloadAndCacheBinary(context, url, assetName, "Downloading nucle-cli...");
}
