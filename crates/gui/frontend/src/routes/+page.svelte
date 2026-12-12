<script lang="ts">
  import { invoke } from "@tauri-apps/api/core";
  import Icon, { type IconName } from "#lib/Icon.svelte";
  import TaskPanel from "#lib/TaskPanel.svelte";
  import { humanBytes, task, type TaskKind } from "#lib/task.svelte.js";

  type PackSummary = {
    generation_idx: number;
    file_count: number;
    dir_count: number;
    blob_count: number;
    new_blob_bytes: number;
    bytes_written: number;
    integrity_hash: string;
  };
  /** `link_target` is set for symlinks. */
  type FileEntry = { path: string; size: number; link_target: string | null };
  type VerifyResult = { generations: number; ok: boolean; message: string };
  type Snapshot = {
    number: number;
    created_ms: number;
    file_count: number;
    total_bytes: number;
    new_bytes: number;
    signed: boolean;
  };
  type View = "backup" | "browse" | "restore";
  type Toast = { id: number; kind: "success" | "error"; text: string };
  type PathAction = { label: string; onclick: () => void };
  type Codec = "zstd" | "brotli" | "none";
  type SignMode = "none" | "file" | "fido2" | "token";
  /** What a signing key is, from `signing_key_info`. */
  type KeyInfo = { kind: string; algorithm: string; publicKey: string; needsPin: boolean };
  type TokenKey = { uri: string; token: string; label: string; algorithm: string };

  const views: { id: View; label: string; icon: IconName; hint: string; task: TaskKind }[] = [
    { id: "backup", label: "Back up", icon: "backup", hint: "Save a folder as a new snapshot", task: "backup" },
    { id: "browse", label: "Browse", icon: "browse", hint: "Inspect and verify an archive", task: "verify" },
    { id: "restore", label: "Restore", icon: "restore", hint: "Extract a snapshot", task: "restore" },
  ];

  const codecs: { id: Codec; label: string; hint: string }[] = [
    { id: "zstd", label: "Zstandard", hint: "Fast, good compression" },
    { id: "brotli", label: "Brotli", hint: "Much slower" },
    { id: "none", label: "None", hint: "Store everything as-is" },
  ];

  const signModes: { id: SignMode; label: string; hint: string }[] = [
    { id: "none", label: "Don't sign", hint: "Snapshots are not signed" },
    { id: "file", label: "Key file", hint: "bpfs or SSH key, ssh-agent" },
    { id: "fido2", label: "Security key", hint: "YubiKey or other FIDO2 key" },
    { id: "token", label: "Smart card", hint: "PIV, PKCS#11" },
  ];

  const MAX_ROWS = 2000;

  /** Signing settings are remembered between runs; the PIN never is. */
  const SIGNING_STORAGE = "backuptool.signing";
  const savedSigning: {
    mode?: SignMode;
    keyFile?: string;
    fido2KeyFile?: string;
    tokenUri?: string;
    module?: string;
  } = (() => {
    try {
      return JSON.parse(localStorage.getItem(SIGNING_STORAGE) ?? "{}");
    } catch {
      return {};
    }
  })();

  let view = $state<View>("backup");
  let archivePath = $state("");
  let archiveIsNew = $state(false);
  let srcDir = $state("");
  let destDir = $state("");
  let codec = $state<Codec>("zstd");
  /** Gitignore-style exclude patterns, one per line. */
  let excludeText = $state("");
  /** Snapshots of the open archive, oldest first. */
  let snapshots = $state<Snapshot[] | null>(null);
  /** Chosen snapshot number for browse/restore; null means the latest. */
  let snapshot = $state<number | null>(null);
  let overwrite = $state(false);
  let deepVerify = $state(false);

  let signMode = $state<SignMode>(savedSigning.mode ?? "none");
  let signKeyFile = $state(savedSigning.keyFile ?? "");
  let fido2KeyFile = $state(savedSigning.fido2KeyFile ?? "");
  let fido2Algorithm = $state<"ecdsa" | "ed25519">("ecdsa");
  let fido2RequirePin = $state(false);
  let fido2Resident = $state(true);
  let provingKey = $state(false);
  let enrolling = $state(false);
  /** Whether the system shows its own security key PIN prompt (Windows). */
  let systemAsksForPin = $state(true);
  invoke<{ systemAsksForPin: boolean }>("security_key_setup_info")
    .then((info) => (systemAsksForPin = info.systemAsksForPin))
    .catch(() => {});
  let tokenUri = $state(savedSigning.tokenUri ?? "");
  let tokenModule = $state(savedSigning.module ?? "");
  let tokenKeys = $state<TokenKey[] | null>(null);
  let findingKeys = $state(false);
  let pin = $state("");
  let keyInfo = $state<KeyInfo | null>(null);
  let keyError = $state("");
  /** Public key (text or file path) that Verify checks signatures against. */
  let verifyKey = $state("");

  let loadingFiles = $state(false);
  let packResult = $state<PackSummary | null>(null);
  let restoreCount = $state<number | null>(null);
  let verifyResult = $state<VerifyResult | null>(null);
  let files = $state<FileEntry[] | null>(null);
  let query = $state("");
  let toasts = $state<Toast[]>([]);
  let toastId = 0;

  const busy = $derived(task.running || loadingFiles || enrolling);
  const current = $derived(views.find((v) => v.id === view)!);
  const archiveName = $derived(baseName(archivePath));
  const filtered = $derived.by(() => {
    if (!files) return [];
    const q = query.trim().toLowerCase();
    return q ? files.filter((f) => f.path.toLowerCase().includes(q)) : files;
  });
  const totalSize = $derived(files?.reduce((sum, f) => sum + f.size, 0) ?? 0);
  const signSpec = $derived(
    signMode === "file" ? signKeyFile : signMode === "fido2" ? fido2KeyFile : signMode === "token" ? tokenUri : "",
  );
  const signReady = $derived(
    signMode === "none" || (!!signSpec && !!keyInfo && (!keyInfo.needsPin || pin !== "")),
  );

  $effect(() => {
    localStorage.setItem(
      SIGNING_STORAGE,
      JSON.stringify({ mode: signMode, keyFile: signKeyFile, fido2KeyFile, tokenUri, module: tokenModule }),
    );
  });

  // Look up the chosen key (and its public key) whenever it changes.
  $effect(() => {
    const spec = signSpec;
    keyInfo = null;
    keyError = "";
    if (!spec) return;
    invoke<KeyInfo>("signing_key_info", { spec })
      .then((info) => {
        if (spec === signSpec) keyInfo = info;
      })
      .catch((e) => {
        if (spec === signSpec) keyError = String(e);
      });
  });

  function baseName(p: string): string {
    return p.split(/[\\/]/).filter(Boolean).pop() ?? "";
  }

  function toast(kind: Toast["kind"], text: string) {
    const id = ++toastId;
    toasts.push({ id, kind, text });
    setTimeout(() => dismiss(id), kind === "error" ? 8000 : 4000);
  }

  function dismiss(id: number) {
    toasts = toasts.filter((t) => t.id !== id);
  }

  function setArchive(path: string, isNew: boolean) {
    archiveIsNew = isNew;
    if (path === archivePath) return;
    archivePath = path;
    files = null;
    verifyResult = null;
    packResult = null;
    restoreCount = null;
    snapshots = null;
    snapshot = null;
    if (!isNew) loadSnapshots();
    if (view === "browse" && !isNew) loadFiles();
  }

  async function loadSnapshots() {
    try {
      snapshots = await invoke<Snapshot[]>("list_snapshots", { path: archivePath });
    } catch {
      snapshots = null; // loadFiles reports open errors
    }
  }

  function snapshotLabel(s: Snapshot, latest: boolean): string {
    const date = new Date(s.created_ms);
    const when = date.toLocaleString(undefined, {
      year: date.getFullYear() === new Date().getFullYear() ? undefined : "numeric",
      month: "short",
      day: "numeric",
      hour: "numeric",
      minute: "2-digit",
    });
    return `#${s.number} · ${when}${latest ? " · latest" : ""}`;
  }

  function selectSnapshot(value: string) {
    snapshot = value === "" ? null : Number(value);
    files = null;
    restoreCount = null;
    if (view === "browse") loadFiles();
  }

  async function openArchive() {
    const picked = await invoke<string | null>("pick_archive_file", { save: false });
    if (picked) setArchive(picked, false);
  }

  async function newArchive() {
    const picked = await invoke<string | null>("pick_archive_file", { save: true });
    if (picked) setArchive(picked.endsWith(".bpfs") ? picked : `${picked}.bpfs`, true);
  }

  async function pickFolder(target: "src" | "dest") {
    const picked = await invoke<string | null>("pick_folder");
    if (!picked) return;
    if (target === "src") srcDir = picked;
    else destDir = picked;
  }

  async function pickKeyFile() {
    const picked = await invoke<string | null>("pick_key_file");
    if (picked) signKeyFile = picked;
  }

  async function pickFido2KeyFile() {
    const picked = await invoke<string | null>("pick_key_file");
    if (picked) fido2KeyFile = picked;
  }

  async function enrollSecurityKey() {
    const path = await invoke<string | null>("pick_new_key_file");
    if (!path) return;
    enrolling = true;
    try {
      fido2KeyFile = await invoke<string>("enroll_security_key", {
        path,
        algorithm: fido2Algorithm,
        requirePin: fido2RequirePin,
        resident: fido2Resident,
        pin: systemAsksForPin ? null : pin,
      });
      toast("success", "Security key set up. Snapshots will ask for a touch when they are signed.");
    } catch (e) {
      toast("error", `Could not set up the security key: ${e}`);
    } finally {
      enrolling = false;
    }
  }

  async function verifyKeyFromSecurityKey() {
    provingKey = true;
    try {
      verifyKey = await invoke<string>("security_key_signer", { path: archivePath, pin: pin || null });
      toast("success", "The security key holds the key that signed this archive. Verify now checks every snapshot against it.");
    } catch (e) {
      toast("error", `Security key: ${e}`);
    } finally {
      provingKey = false;
    }
  }

  async function pickVerifyKey() {
    const picked = await invoke<string | null>("pick_key_file");
    if (picked) verifyKey = picked;
  }

  async function findTokenKeys() {
    findingKeys = true;
    try {
      tokenKeys = await invoke<TokenKey[]>("list_token_keys", { module: tokenModule || null });
      if (tokenKeys.length === 0) toast("error", "No keys found. Is the security key plugged in?");
      else if (!tokenKeys.some((k) => k.uri === tokenUri)) tokenUri = tokenKeys[0].uri;
    } catch (e) {
      tokenKeys = null;
      toast("error", `Could not list security keys: ${e}`);
    } finally {
      findingKeys = false;
    }
  }

  function selectView(v: View) {
    view = v;
    if (v === "browse" && archivePath && !archiveIsNew && !files) loadFiles();
  }

  async function doPack() {
    packResult = null;
    const summary = await task.run<PackSummary>("backup", "pack_archive", {
      src: srcDir,
      out: archivePath,
      compression: codec,
      exclude: excludeText.split("\n"),
      signing: signMode === "none" ? null : { key: signSpec, pin: keyInfo?.needsPin ? pin : null },
    });
    if (!summary) {
      if (task.status === "failed") toast("error", "Backup failed. See the log for details.");
      return;
    }
    packResult = summary;
    archiveIsNew = false;
    files = null;
    verifyResult = null;
    snapshot = null;
    loadSnapshots();
    toast("success", `Snapshot #${summary.generation_idx + 1} saved`);
  }

  async function loadFiles() {
    loadingFiles = true;
    try {
      files = await invoke<FileEntry[]>("list_archive", { path: archivePath, snapshot });
    } catch (e) {
      files = null;
      toast("error", `Could not open archive: ${e}`);
    } finally {
      loadingFiles = false;
    }
  }

  async function doVerify() {
    const deep = deepVerify;
    verifyResult = null;
    const result = await task.run<VerifyResult>("verify", "verify_archive", {
      path: archivePath,
      deep,
      publicKey: verifyKey.trim() || null,
    });
    if (!result) return;
    verifyResult = result;
    if (result.ok) toast("success", `Archive verified${deep ? " (including contents)" : ""}`);
    else toast("error", "Verification found a problem");
  }

  async function doRestore() {
    restoreCount = null;
    const count = await task.run<number>("restore", "extract_archive", {
      path: archivePath,
      dest: destDir,
      snapshot,
      overwrite,
    });
    if (count === undefined) {
      if (task.status === "failed") toast("error", "Restore failed. See the log for details.");
      return;
    }
    restoreCount = count;
    toast("success", `Restored ${count.toLocaleString()} files`);
  }

  async function copy(text: string) {
    try {
      await navigator.clipboard.writeText(text);
      toast("success", "Copied to clipboard");
    } catch {
      toast("error", "Could not access the clipboard");
    }
  }
</script>

{#snippet snapshotSelect()}
  <select
    class="snapshot-select"
    aria-label="Snapshot"
    disabled={busy || !snapshots}
    value={snapshot === null ? "" : String(snapshot)}
    onchange={(e) => selectSnapshot(e.currentTarget.value)}
  >
    {#if snapshots}
      {#each [...snapshots].reverse() as s, i (s.number)}
        <option value={i === 0 ? "" : String(s.number)}>{snapshotLabel(s, i === 0)}</option>
      {/each}
    {:else}
      <option value="">Latest snapshot</option>
    {/if}
  </select>
{/snippet}

{#snippet pathField(label: string, value: string, placeholder: string, icon: IconName, actions: PathAction[])}
  <div class="field">
    <span class="field-label">{label}</span>
    <div class="path-picker" class:empty={!value}>
      <button class="path-main" onclick={actions[0].onclick} disabled={busy}>
        <span class="path-icon"><Icon name={icon} /></span>
        <span class="path-text">
          {#if value}
            <span class="path-name">{baseName(value) || value}</span>
            <span class="path-full"><bdi>{value}</bdi></span>
          {:else}
            <span class="path-name">{placeholder}</span>
          {/if}
        </span>
      </button>
      <span class="path-actions">
        {#each actions as action (action.label)}
          <button class="path-action" onclick={action.onclick} disabled={busy}>{action.label}</button>
        {/each}
      </span>
    </div>
  </div>
{/snippet}

{#snippet toggle(label: string, description: string, checked: boolean, onchange: (v: boolean) => void)}
  <label class="toggle">
    <span class="toggle-text">
      <span class="toggle-label">{label}</span>
      <span class="toggle-desc">{description}</span>
    </span>
    <input
      type="checkbox"
      role="switch"
      {checked}
      disabled={busy}
      onchange={(e) => onchange(e.currentTarget.checked)}
    />
    <span class="switch" aria-hidden="true"></span>
  </label>
{/snippet}

{#snippet stat(label: string, value: string)}
  <div class="stat">
    <span class="stat-value tabular">{value}</span>
    <span class="stat-label">{label}</span>
  </div>
{/snippet}

<div class="app">
  <aside class="sidebar">
    <div class="brand">
      <img src="/favicon.png" alt="" width="28" height="28" />
      <span class="label">backuptool</span>
    </div>

    <nav>
      {#each views as v (v.id)}
        <button class="nav-item" class:active={view === v.id} title={v.label} onclick={() => selectView(v.id)}>
          <Icon name={v.icon} />
          <span class="label">{v.label}</span>
          {#if task.running && task.kind === v.task}
            <span class="nav-busy spinner" aria-label="Running"></span>
          {/if}
        </button>
      {/each}
    </nav>

    <div class="archive-card">
      <span class="archive-card-label label">Archive</span>
      {#if archivePath}
        <div class="archive-current" title={archivePath}>
          <Icon name="archive" size={16} />
          <span class="label">{archiveName}</span>
        </div>
      {:else}
        <p class="archive-none label">No archive selected</p>
      {/if}
      <div class="archive-actions">
        <button class="btn btn-sm" title="Open archive" onclick={openArchive} disabled={busy}>
          <Icon name="archive" size={14} /><span class="label">Open</span>
        </button>
        <button class="btn btn-sm" title="New archive" onclick={newArchive} disabled={busy}>
          <Icon name="plus" size={14} /><span class="label">New</span>
        </button>
      </div>
    </div>
  </aside>

  <main class="content">
    {#if busy}<div class="top-progress" aria-hidden="true"></div>{/if}

    <div class="page">
      <header class="page-header">
        <h1>{current.label}</h1>
        <p>{current.hint}</p>
      </header>

      {#if view === "backup"}
        <div class="columns">
          <div class="col">
            <section class="card">
              {@render pathField("Source folder", srcDir, "Choose a folder to back up", "folder", [
                { label: srcDir ? "Change" : "Choose", onclick: () => pickFolder("src") },
              ])}
              {@render pathField("Archive", archivePath, "Open an existing archive or create a new one", "archive", [
                { label: archivePath ? "Open…" : "Open existing", onclick: openArchive },
                { label: archivePath ? "New…" : "Create new", onclick: newArchive },
              ])}
              {#if archivePath}
                <p class="note">
                  {#if archiveIsNew}
                    A new archive will be created here on the first backup.
                  {:else}
                    New snapshots are appended to the archive. Files already stored in earlier snapshots are not stored again.
                  {/if}
                </p>
              {/if}

              <div class="divider"></div>

              <span class="field-label">Compression</span>
              <div class="segmented" role="radiogroup" aria-label="Compression">
                {#each codecs as c (c.id)}
                  <button
                    role="radio"
                    aria-checked={codec === c.id}
                    class:selected={codec === c.id}
                    disabled={busy}
                    onclick={() => (codec = c.id)}
                  >
                    <span class="segment-label">{c.label}</span>
                    <span class="segment-hint">{c.hint}</span>
                  </button>
                {/each}
              </div>
              <p class="note">Photos, videos and archives are always stored as-is.</p>

              <div class="divider"></div>

              <label class="field-label" for="exclude">Exclude</label>
              <textarea
                id="exclude"
                class="exclude"
                rows="3"
                spellcheck="false"
                placeholder={"node_modules/\n*.tmp\n/build"}
                disabled={busy}
                bind:value={excludeText}
              ></textarea>
              <p class="note">
                One pattern per line, in .gitignore style, relative to the source folder. An archive stored inside the source folder is always left out.
              </p>

              <div class="divider"></div>

              <span class="field-label">Signing</span>
              <div class="segmented" role="radiogroup" aria-label="Signing">
                {#each signModes as m (m.id)}
                  <button
                    role="radio"
                    aria-checked={signMode === m.id}
                    class:selected={signMode === m.id}
                    disabled={busy}
                    onclick={() => (signMode = m.id)}
                  >
                    <span class="segment-label">{m.label}</span>
                    <span class="segment-hint">{m.hint}</span>
                  </button>
                {/each}
              </div>

              {#if signMode === "file"}
                <div class="sign-detail">
                  {@render pathField("Key", signKeyFile, "Choose a key file", "key", [
                    { label: signKeyFile ? "Change" : "Choose", onclick: pickKeyFile },
                  ])}
                  <p class="note">
                    A key from <code>bpfs-cli keygen</code>, an OpenSSH private key, or the <code>.pub</code> file of a
                    key loaded in ssh-agent. Load passphrase-protected keys into ssh-agent and choose their
                    <code>.pub</code> file.
                  </p>
                </div>
              {:else if signMode === "fido2"}
                <div class="sign-detail">
                  {@render pathField("Key", fido2KeyFile, "Set up a security key, or choose its key file", "key", [
                    { label: fido2KeyFile ? "Change" : "Choose", onclick: pickFido2KeyFile },
                    { label: "Set up new", onclick: enrollSecurityKey },
                  ])}
                  {#if !systemAsksForPin}
                    <div class="field">
                      <label class="field-label" for="fido2-pin">PIN</label>
                      <input
                        id="fido2-pin"
                        class="text-input"
                        type="password"
                        autocomplete="off"
                        placeholder="Only if the security key has a PIN"
                        disabled={busy || enrolling}
                        bind:value={pin}
                      />
                    </div>
                  {/if}
                  <details class="advanced">
                    <summary>New key settings</summary>
                    <div class="token-row">
                      <select class="snapshot-select" aria-label="Key type" bind:value={fido2Algorithm} disabled={busy || enrolling}>
                        <option value="ecdsa">ECDSA P-256 (every security key)</option>
                        <option value="ed25519">Ed25519 (newer security keys)</option>
                      </select>
                    </div>
                    <label class="check">
                      <input type="checkbox" bind:checked={fido2RequirePin} disabled={busy || enrolling} />
                      Ask for the PIN on every signature, not just a touch
                    </label>
                    <label class="check">
                      <input type="checkbox" bind:checked={fido2Resident} disabled={busy || enrolling} />
                      Store the key on the security key, so archives can be verified with it alone
                    </label>
                  </details>
                  {#if enrolling}
                    <p class="note"><span class="spinner"></span> Touch your security key to make the new key…</p>
                  {/if}
                  <p class="note">
                    Works with a YubiKey or any other FIDO2 security key, with no extra software. <strong>Set up new</strong>
                    makes a key on the security key and saves a small key file that only works with it; signing asks for a
                    touch. Keys from <code>ssh-keygen -t ed25519-sk</code> work too.
                  </p>
                </div>
              {:else if signMode === "token"}
                <div class="sign-detail">
                  <div class="field">
                    <span class="field-label">Key</span>
                    <div class="token-row">
                      <select class="snapshot-select" aria-label="Security key" bind:value={tokenUri} disabled={busy || !tokenKeys?.length}>
                        {#if tokenKeys?.length}
                          {#each tokenKeys as k (k.uri)}
                            <option value={k.uri}>{k.token} · {k.label || "unnamed"} · {k.algorithm}</option>
                          {/each}
                        {:else if tokenUri}
                          <option value={tokenUri}>Last used key</option>
                        {:else}
                          <option value="">No key chosen</option>
                        {/if}
                      </select>
                      <button class="btn" onclick={findTokenKeys} disabled={busy || findingKeys}>
                        {#if findingKeys}<span class="spinner"></span>{/if} Find keys
                      </button>
                    </div>
                  </div>
                  <div class="field">
                    <label class="field-label" for="pin">PIN</label>
                    <input
                      id="pin"
                      class="text-input"
                      type="password"
                      autocomplete="off"
                      placeholder={keyInfo && !keyInfo.needsPin ? "Given in the key URI" : "Security key PIN"}
                      disabled={busy || (keyInfo !== null && !keyInfo.needsPin)}
                      bind:value={pin}
                    />
                  </div>
                  <details class="advanced">
                    <summary>PKCS#11 module</summary>
                    <input
                      class="text-input"
                      spellcheck="false"
                      placeholder="Default: Yubico PIV Tool (ykcs11) or OpenSC"
                      disabled={busy}
                      bind:value={tokenModule}
                    />
                  </details>
                  <p class="note">
                    Signs with a PIV key on a YubiKey, Nitrokey or smart card through PKCS#11. Install Yubico PIV Tool or
                    OpenSC first. Touch the key if it blinks while the snapshot is being signed.
                  </p>
                </div>
              {/if}

              {#if signMode !== "none"}
                {#if keyError}
                  <p class="note error-text">{keyError}</p>
                {:else if keyInfo}
                  <div class="hash">
                    <span class="field-label">Public key · {keyInfo.algorithm}</span>
                    <div class="hash-row">
                      <code title={keyInfo.publicKey}>{keyInfo.publicKey}</code>
                      <button class="btn btn-icon" title="Copy" onclick={() => copy(keyInfo!.publicKey)}>
                        <Icon name="copy" size={16} />
                      </button>
                    </div>
                    <p class="note">Give this to Verify on the Browse page to check the snapshots' signatures.</p>
                  </div>
                {/if}
              {/if}

              <div class="card-footer">
                <button class="btn btn-primary" onclick={doPack} disabled={busy || !srcDir || !archivePath || !signReady}>
                  {#if task.running && task.kind === "backup"}
                    <span class="spinner"></span> Backing up…
                  {:else}
                    <Icon name="backup" size={16} /> Back up now
                  {/if}
                </button>
              </div>
            </section>

            {#if packResult}
              <section class="card">
                <div class="result-head">
                  <span class="badge badge-success">
                    <Icon name="check" size={14} /> Snapshot #{packResult.generation_idx + 1}
                  </span>
                </div>
                <div class="stats">
                  {@render stat("Files", packResult.file_count.toLocaleString())}
                  {@render stat("Folders", packResult.dir_count.toLocaleString())}
                  {@render stat("New data", humanBytes(packResult.new_blob_bytes))}
                  {@render stat("Written", humanBytes(packResult.bytes_written))}
                </div>
                <div class="hash">
                  <span class="field-label">Integrity hash</span>
                  <div class="hash-row">
                    <code>{packResult.integrity_hash}</code>
                    <button class="btn btn-icon" title="Copy" onclick={() => copy(packResult!.integrity_hash)}>
                      <Icon name="copy" size={16} />
                    </button>
                  </div>
                </div>
              </section>
            {/if}
          </div>

          <div class="col">
            <TaskPanel kind="backup" idleText="Progress and a detailed log appear here while a backup runs." />
          </div>
        </div>
      {:else if view === "browse"}
        {#if !archivePath || archiveIsNew}
          <section class="card empty-state">
            <Icon name="archive" size={36} />
            <h2>No archive open</h2>
            <p>Open an archive to see its files and check its integrity.</p>
            <button class="btn btn-primary" onclick={openArchive} disabled={busy}>Open archive…</button>
          </section>
        {:else}
          <div class="columns">
            <div class="col">
              <section class="card files">
                <div class="files-toolbar">
                  {@render snapshotSelect()}
                  <div class="search">
                    <Icon name="search" size={16} />
                    <input type="search" placeholder="Filter files" bind:value={query} />
                  </div>
                  {#if files}
                    <span class="muted tabular">
                      {filtered.length.toLocaleString()} of {files.length.toLocaleString()} · {humanBytes(totalSize)}
                    </span>
                  {/if}
                  <button class="btn btn-icon" title="Reload" onclick={loadFiles} disabled={busy}>
                    <Icon name="refresh" size={16} />
                  </button>
                </div>

                {#if loadingFiles}
                  <div class="files-empty"><span class="spinner"></span> Loading files…</div>
                {:else if !files}
                  <div class="files-empty">
                    <button class="btn" onclick={loadFiles} disabled={busy}>Load files</button>
                  </div>
                {:else if filtered.length === 0}
                  <div class="files-empty">
                    {files.length ? "No files match your filter." : "This snapshot is empty."}
                  </div>
                {:else}
                  <div class="table">
                    <div class="row head">
                      <span>Name</span>
                      <span class="size">Size</span>
                    </div>
                    {#each filtered.slice(0, MAX_ROWS) as f (f.path)}
                      <div class="row">
                        <span class="name" title={f.link_target === null ? f.path : `${f.path} → ${f.link_target}`}>
                          <Icon name={f.link_target === null ? "file" : "link"} size={15} />
                          <span class="dir">{f.path.slice(0, f.path.length - baseName(f.path).length)}</span>
                          <span class="base">{baseName(f.path)}</span>
                          {#if f.link_target !== null}
                            <span class="target">→ <bdi>{f.link_target}</bdi></span>
                          {/if}
                        </span>
                        <span class="size tabular">{f.link_target === null ? humanBytes(f.size) : "link"}</span>
                      </div>
                    {/each}
                    {#if filtered.length > MAX_ROWS}
                      <div class="files-empty">
                        Showing the first {MAX_ROWS.toLocaleString()} files. Filter to narrow down.
                      </div>
                    {/if}
                  </div>
                {/if}
              </section>
            </div>

            <div class="col">
              <section class="card verify">
                <div class="verify-main">
                  <span class="verify-icon" class:ok={verifyResult?.ok} class:bad={verifyResult && !verifyResult.ok}>
                    <Icon name={verifyResult && !verifyResult.ok ? "alert" : "shield"} size={22} />
                  </span>
                  <div class="verify-text">
                    {#if !verifyResult}
                      <strong>Integrity not checked</strong>
                      <span>Re-hashes all archive data on disk.</span>
                    {:else if verifyResult.ok}
                      <strong>Archive is intact</strong>
                      <span>
                        {verifyResult.generations} snapshot{verifyResult.generations === 1 ? "" : "s"} verified ·
                        {verifyResult.message}
                      </span>
                    {:else}
                      <strong>Verification failed</strong>
                      <span class="error-text">{verifyResult.message}</span>
                    {/if}
                  </div>
                </div>
                <div class="verify-actions">
                  <label class="check" title="Also decompress every file and check its hash">
                    <input type="checkbox" bind:checked={deepVerify} disabled={busy} />
                    Check file contents
                  </label>
                  <button class="btn" onclick={doVerify} disabled={busy}>
                    {#if task.running && task.kind === "verify"}
                      <span class="spinner"></span> Verifying…
                    {:else}
                      Verify
                    {/if}
                  </button>
                </div>
                <div class="verify-key">
                  <label class="field-label" for="verify-key">Signed by (optional)</label>
                  <div class="token-row">
                    <input
                      id="verify-key"
                      class="text-input"
                      spellcheck="false"
                      placeholder="Paste a public key, or choose a .pub file"
                      disabled={busy}
                      bind:value={verifyKey}
                    />
                    <button class="btn" onclick={pickVerifyKey} disabled={busy || provingKey}>Choose…</button>
                    <button
                      class="btn"
                      onclick={verifyKeyFromSecurityKey}
                      disabled={busy || provingKey || !archivePath}
                      title="Touch the security key that signed this archive; no key file needed"
                    >
                      {#if provingKey}<span class="spinner"></span>{/if} Security key
                    </button>
                  </div>
                  <p class="note">
                    With a public key, every snapshot must be signed by it. <strong>Security key</strong> gets it from the
                    security key that signed the archive, if the key is stored on it.
                  </p>
                </div>
              </section>
              <TaskPanel
                kind="verify"
                skipPhases={deepVerify ? [] : ["verifyingContent"]}
                idleText="Verification progress and log appear here."
              />
            </div>
          </div>
        {/if}
      {:else}
        <div class="columns">
          <div class="col">
            <section class="card">
              {@render pathField("Archive", archivePath, "Open an archive", "archive", [
                { label: archivePath ? "Change" : "Choose", onclick: openArchive },
              ])}
              {@render pathField("Destination", destDir, "Choose where to restore files", "folder", [
                { label: destDir ? "Change" : "Choose", onclick: () => pickFolder("dest") },
              ])}
              {#if archivePath && !archiveIsNew}
                <div class="field">
                  <span class="field-label">Snapshot</span>
                  {@render snapshotSelect()}
                </div>
              {/if}
              <div class="divider"></div>
              {@render toggle(
                "Overwrite existing files",
                "Replace files that already exist in the destination.",
                overwrite,
                (v) => (overwrite = v),
              )}
              <div class="card-footer">
                <button
                  class="btn btn-primary"
                  onclick={doRestore}
                  disabled={busy || !archivePath || archiveIsNew || !destDir}
                >
                  {#if task.running && task.kind === "restore"}
                    <span class="spinner"></span> Restoring…
                  {:else}
                    <Icon name="restore" size={16} />
                    {snapshot === null ? "Restore latest snapshot" : `Restore snapshot #${snapshot}`}
                  {/if}
                </button>
              </div>
            </section>

            {#if restoreCount !== null}
              <section class="card">
                <div class="result-head">
                  <span class="badge badge-success"><Icon name="check" size={14} /> Restore complete</span>
                </div>
                <p class="note">{restoreCount.toLocaleString()} files written to <code>{destDir}</code></p>
              </section>
            {/if}
          </div>

          <div class="col">
            <TaskPanel kind="restore" idleText="Restore progress and log appear here." />
          </div>
        </div>
      {/if}
    </div>
  </main>
</div>

<div class="toasts" aria-live="polite">
  {#each toasts as t (t.id)}
    <div class="toast {t.kind}">
      <Icon name={t.kind === "success" ? "check" : "alert"} size={16} />
      <span>{t.text}</span>
      <button class="btn btn-icon" title="Dismiss" onclick={() => dismiss(t.id)}>
        <Icon name="close" size={14} />
      </button>
    </div>
  {/each}
</div>

<style>
  .app {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    height: 100vh;
  }

  /* Sidebar */
  .sidebar {
    display: flex;
    flex-direction: column;
    gap: 20px;
    width: 224px;
    padding: 18px 12px;
    overflow-y: auto;
    background: var(--sidebar);
    border-right: 1px solid var(--border);
  }

  .brand {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 0 8px;
    font-size: 15px;
    font-weight: 600;
    letter-spacing: -0.01em;
  }

  .brand img {
    flex: none;
    border-radius: 7px;
  }

  nav {
    display: flex;
    flex-direction: column;
    gap: 2px;
  }

  .nav-item {
    display: flex;
    align-items: center;
    gap: 10px;
    padding: 8px 10px;
    border: none;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--text-2);
    font-weight: 500;
    text-align: left;
    cursor: pointer;
    transition: background 0.12s, color 0.12s;
  }

  .nav-item :global(svg) {
    flex: none;
  }

  .nav-item:hover {
    background: var(--surface-2);
    color: var(--text);
  }

  .nav-item.active {
    background: var(--accent-soft);
    color: var(--accent);
  }

  .nav-busy {
    width: 12px;
    height: 12px;
    margin-left: auto;
  }

  .archive-card {
    display: flex;
    flex-direction: column;
    gap: 8px;
    margin-top: auto;
    padding: 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
  }

  .archive-card-label {
    color: var(--text-3);
    font-size: 11px;
    font-weight: 600;
    letter-spacing: 0.06em;
    text-transform: uppercase;
  }

  .archive-current {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    font-weight: 500;
  }

  .archive-current :global(svg) {
    flex: none;
  }

  .archive-current span {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .archive-none {
    margin: 0;
    color: var(--text-3);
  }

  .archive-actions {
    display: flex;
    gap: 6px;
  }

  .archive-actions .btn {
    flex: 1;
  }

  /* Content */
  .content {
    position: relative;
    height: 100vh;
    overflow: auto;
  }

  .top-progress {
    position: sticky;
    top: 0;
    z-index: 5;
    height: 2px;
    margin-bottom: -2px;
    overflow: hidden;
    background: var(--accent-soft);
  }

  .top-progress::after {
    content: "";
    position: absolute;
    inset: 0;
    width: 35%;
    background: var(--accent);
    animation: slide 1.1s ease-in-out infinite;
  }

  @keyframes slide {
    from {
      transform: translateX(-100%);
    }
    to {
      transform: translateX(300%);
    }
  }

  .page {
    display: flex;
    flex-direction: column;
    height: 100%;
    max-width: 1440px;
    margin: 0 auto;
    padding: clamp(16px, 3vw, 32px) clamp(16px, 3vw, 40px);
  }

  .page-header {
    flex: none;
    margin-bottom: 20px;
  }

  .page-header h1 {
    margin: 0;
    font-size: 22px;
    font-weight: 650;
    letter-spacing: -0.02em;
  }

  .page-header p {
    margin: 2px 0 0;
    color: var(--text-2);
  }

  .columns {
    display: grid;
    flex: 1;
    grid-template-columns: minmax(0, 1.15fr) minmax(0, 1fr);
    gap: 16px;
    min-height: 0;
  }

  .col {
    display: flex;
    flex-direction: column;
    gap: 16px;
    min-height: 0;
    margin: -4px;
    padding: 4px;
    overflow-y: auto;
  }

  .card-footer {
    display: flex;
    justify-content: flex-end;
    margin-top: 20px;
  }

  .divider {
    height: 1px;
    margin: 18px 0;
    background: var(--border);
  }

  .note {
    margin: 6px 0 0;
    color: var(--text-2);
    font-size: 13px;
  }

  .snapshot-select {
    flex-shrink: 1;
    min-width: 0;
    max-width: 220px;
    height: 32px;
    padding: 0 8px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text);
    font: inherit;
    font-size: 13px;
  }

  .field .snapshot-select {
    width: 100%;
    max-width: none;
  }

  .exclude {
    display: block;
    box-sizing: border-box;
    width: 100%;
    padding: 8px 10px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text);
    font: 13px/1.5 var(--mono);
    resize: vertical;
  }

  .text-input {
    display: block;
    box-sizing: border-box;
    width: 100%;
    height: 32px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text);
    font: 13px var(--mono);
  }

  .text-input:focus {
    border-color: var(--accent);
    outline: none;
  }

  .sign-detail {
    margin-top: 14px;
  }

  .token-row {
    display: flex;
    gap: 8px;
    align-items: center;
  }

  .token-row .snapshot-select,
  .token-row .text-input {
    flex: 1;
    max-width: none;
  }

  .advanced {
    margin-top: 14px;
    color: var(--text-2);
    font-size: 13px;
  }

  .advanced summary {
    margin-bottom: 8px;
    cursor: pointer;
  }

  .verify-key {
    flex-basis: 100%;
  }

  .exclude:focus {
    border-color: var(--accent);
    outline: none;
  }

  /* Path picker */
  .field + .field {
    margin-top: 14px;
  }

  .path-picker {
    display: flex;
    align-items: center;
    gap: 4px;
    padding-right: 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface-2);
    transition: border-color 0.12s;
  }

  .path-picker:hover:has(button:not(:disabled)) {
    border-color: var(--accent);
  }

  .path-picker.empty {
    border-style: dashed;
    background: none;
  }

  .path-main {
    display: flex;
    flex: 1;
    align-items: center;
    gap: 12px;
    min-width: 0;
    padding: 10px 12px;
    border: none;
    background: none;
    text-align: left;
    cursor: pointer;
  }

  .path-main:disabled {
    cursor: not-allowed;
  }

  .path-icon {
    display: grid;
    flex: none;
    place-items: center;
    width: 34px;
    height: 34px;
    border-radius: 8px;
    background: var(--accent-soft);
    color: var(--accent);
  }

  .path-text {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-width: 0;
  }

  .path-name {
    overflow: hidden;
    font-weight: 500;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .empty .path-name {
    color: var(--text-2);
    font-weight: 400;
    white-space: normal;
  }

  .path-full {
    overflow: hidden;
    color: var(--text-3);
    font-size: 12px;
    text-overflow: ellipsis;
    white-space: nowrap;
    direction: rtl;
    text-align: left;
  }

  .path-actions {
    display: flex;
    flex: none;
    flex-wrap: wrap;
    justify-content: flex-end;
  }

  .path-action {
    height: 30px;
    padding: 0 10px;
    border: none;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--accent);
    font-size: 13px;
    font-weight: 500;
    white-space: nowrap;
    cursor: pointer;
  }

  .path-action:hover:not(:disabled) {
    background: var(--accent-soft);
  }

  .path-action:disabled {
    opacity: 0.5;
    cursor: not-allowed;
  }

  /* Compression choice */
  .segmented {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(130px, 1fr));
    gap: 8px;
  }

  .segmented button {
    display: flex;
    flex-direction: column;
    align-items: flex-start;
    padding: 10px 12px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    text-align: left;
    cursor: pointer;
    transition: border-color 0.12s, background 0.12s;
  }

  .segmented button:hover:not(:disabled) {
    border-color: var(--border-strong);
  }

  .segmented button.selected {
    border-color: var(--accent);
    background: var(--accent-soft);
  }

  .segmented button:disabled {
    opacity: 0.6;
    cursor: not-allowed;
  }

  .segment-label {
    font-weight: 600;
  }

  .selected .segment-label {
    color: var(--accent);
  }

  .segment-hint {
    color: var(--text-2);
    font-size: 12px;
  }

  /* Toggle */
  .toggle {
    position: relative;
    display: flex;
    align-items: center;
    gap: 16px;
    cursor: pointer;
  }

  .toggle-text {
    display: flex;
    flex: 1;
    flex-direction: column;
  }

  .toggle-label {
    font-weight: 500;
  }

  .toggle-desc {
    color: var(--text-2);
    font-size: 13px;
  }

  .toggle input {
    position: absolute;
    opacity: 0;
    pointer-events: none;
  }

  .switch {
    position: relative;
    flex: none;
    width: 36px;
    height: 20px;
    border-radius: 20px;
    background: var(--border-strong);
    transition: background 0.15s;
  }

  .switch::after {
    content: "";
    position: absolute;
    top: 2px;
    left: 2px;
    width: 16px;
    height: 16px;
    border-radius: 50%;
    background: #fff;
    box-shadow: 0 1px 2px rgb(0 0 0 / 0.25);
    transition: transform 0.15s;
  }

  .toggle input:checked + .switch {
    background: var(--accent);
  }

  .toggle input:checked + .switch::after {
    transform: translateX(16px);
  }

  .toggle input:focus-visible + .switch {
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .toggle input:disabled + .switch {
    opacity: 0.5;
  }

  .check {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    color: var(--text-2);
    white-space: nowrap;
    cursor: pointer;
  }

  .check input {
    accent-color: var(--accent);
  }

  .advanced .check {
    display: flex;
    margin-top: 8px;
    white-space: normal;
  }

  /* Results */
  .result-head {
    margin-bottom: 16px;
  }

  .badge {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 3px 10px;
    border-radius: 20px;
    font-size: 12.5px;
    font-weight: 600;
  }

  .badge-success {
    background: var(--success-soft);
    color: var(--success);
  }

  .stats {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(120px, 1fr));
    gap: 12px;
  }

  .stat {
    display: flex;
    flex-direction: column;
    padding: 12px 14px;
    border-radius: var(--radius);
    background: var(--surface-2);
  }

  .stat-value {
    font-size: 20px;
    font-weight: 650;
    letter-spacing: -0.02em;
  }

  .stat-label {
    color: var(--text-2);
    font-size: 12px;
  }

  .hash {
    margin-top: 16px;
  }

  .hash-row {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 6px 6px 12px;
    border-radius: 8px;
    background: var(--surface-2);
  }

  .hash-row code {
    flex: 1;
    overflow: hidden;
    color: var(--text-2);
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* Empty state */
  .empty-state {
    display: flex;
    flex-direction: column;
    align-items: center;
    padding: 48px 20px;
    color: var(--text-3);
    text-align: center;
  }

  .empty-state h2 {
    margin: 12px 0 4px;
    color: var(--text);
    font-size: 16px;
  }

  .empty-state p {
    margin: 0 0 18px;
    color: var(--text-2);
  }

  /* Verify */
  .verify {
    display: flex;
    flex: none;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
  }

  .verify-main {
    display: flex;
    flex: 1 1 220px;
    align-items: center;
    gap: 14px;
    min-width: 0;
  }

  .verify-icon {
    display: grid;
    flex: none;
    place-items: center;
    width: 42px;
    height: 42px;
    border-radius: 50%;
    background: var(--surface-2);
    color: var(--text-3);
  }

  .verify-icon.ok {
    background: var(--success-soft);
    color: var(--success);
  }

  .verify-icon.bad {
    background: var(--danger-soft);
    color: var(--danger);
  }

  .verify-text {
    display: flex;
    flex-direction: column;
    min-width: 0;
  }

  .verify-text span {
    color: var(--text-2);
    font-size: 13px;
  }

  .error-text {
    color: var(--danger) !important;
    overflow-wrap: anywhere;
  }

  .verify-actions {
    display: flex;
    align-items: center;
    gap: 14px;
    margin-left: auto;
  }

  /* Files */
  .files {
    display: flex;
    flex: 1;
    flex-direction: column;
    min-height: 320px;
    padding: 0;
    overflow: hidden;
  }

  .files-toolbar {
    display: flex;
    flex: none;
    align-items: center;
    gap: 12px;
    padding: 12px 12px 12px 16px;
    border-bottom: 1px solid var(--border);
  }

  .search {
    display: flex;
    flex: 1;
    align-items: center;
    gap: 8px;
    min-width: 120px;
    height: 32px;
    padding: 0 10px;
    border: 1px solid var(--border);
    border-radius: 8px;
    background: var(--surface-2);
    color: var(--text-3);
  }

  .search:focus-within {
    border-color: var(--accent);
  }

  .search input {
    flex: 1;
    min-width: 0;
    border: none;
    outline: none;
    background: none;
    color: var(--text);
  }

  .files-empty {
    display: flex;
    align-items: center;
    justify-content: center;
    gap: 8px;
    padding: 28px;
    color: var(--text-3);
  }

  .table {
    flex: 1;
    min-height: 0;
    overflow-y: auto;
  }

  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 16px;
    padding: 7px 16px;
    border-bottom: 1px solid var(--border);
    font-size: 13px;
  }

  .row:not(.head):hover {
    background: var(--surface-2);
  }

  .row.head {
    position: sticky;
    top: 0;
    z-index: 1;
    background: var(--surface);
    color: var(--text-3);
    font-size: 11.5px;
    font-weight: 600;
    letter-spacing: 0.04em;
    text-transform: uppercase;
  }

  .name {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
    overflow: hidden;
    white-space: nowrap;
  }

  .name :global(svg) {
    flex: none;
    color: var(--text-3);
  }

  .name .dir {
    flex-shrink: 1;
    overflow: hidden;
    color: var(--text-3);
    text-overflow: ellipsis;
  }

  .name .base {
    flex-shrink: 0;
    max-width: 75%;
    overflow: hidden;
    text-overflow: ellipsis;
  }

  .name .target {
    flex-shrink: 2;
    min-width: 0;
    overflow: hidden;
    color: var(--text-3);
    text-overflow: ellipsis;
  }

  .size {
    flex: none;
    color: var(--text-2);
  }

  /* Toasts */
  .toasts {
    position: fixed;
    right: 20px;
    bottom: 20px;
    z-index: 10;
    display: flex;
    flex-direction: column;
    gap: 8px;
    max-width: min(420px, calc(100vw - 40px));
  }

  .toast {
    display: flex;
    align-items: flex-start;
    gap: 10px;
    padding: 10px 6px 10px 14px;
    border: 1px solid var(--border);
    border-radius: var(--radius);
    background: var(--surface);
    box-shadow: var(--shadow-md);
    animation: pop 0.18s ease-out;
  }

  .toast > :global(svg) {
    flex: none;
    margin-top: 2px;
  }

  .toast span {
    flex: 1;
    overflow-wrap: anywhere;
  }

  .toast .btn-icon {
    width: 22px;
    height: 22px;
  }

  .toast.success > :global(svg) {
    color: var(--success);
  }

  .toast.error > :global(svg) {
    color: var(--danger);
  }

  @keyframes pop {
    from {
      opacity: 0;
      transform: translateY(6px);
    }
  }

  /* Narrower windows: one column, the page scrolls as a whole. */
  @media (max-width: 1080px) {
    .page {
      height: auto;
      min-height: 100%;
    }

    .columns {
      grid-template-columns: minmax(0, 1fr);
    }

    .col {
      overflow: visible;
    }

    .col :global(.log-card) {
      flex: none;
      height: 320px;
    }

    .files {
      flex: none;
      height: 60vh;
    }
  }

  /* Narrow windows: collapse the sidebar into an icon rail. */
  @media (max-width: 760px) {
    .sidebar {
      align-items: center;
      width: 64px;
      padding: 16px 8px;
    }

    .sidebar .label {
      display: none;
    }

    .brand {
      padding: 0;
    }

    .nav-item {
      justify-content: center;
      width: 44px;
      height: 40px;
      padding: 0;
    }

    .nav-busy {
      display: none;
    }

    .archive-card {
      padding: 8px 4px;
      border: none;
      background: none;
    }

    .archive-current {
      justify-content: center;
      color: var(--accent);
    }

    .archive-actions {
      flex-direction: column;
    }

    .archive-actions .btn {
      width: 36px;
      height: 32px;
      padding: 0;
    }
  }
</style>
