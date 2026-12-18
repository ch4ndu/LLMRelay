import { useEffect, useRef, useState } from "react";
import { ApiError, providerCompatibility, type CompatibilityRequest } from "../api";
import { localTime } from "../localTime";
import type { CompatibilityUpdateStatus } from "../types";

function updateFailure(kind: CompatibilityRequest["kind"], cause: unknown): string {
  if (cause instanceof ApiError) {
    if (cause.status === 404 || cause.status === 422 && cause.message.includes("Check for an app update")) {
      return "Update LLMRelay and restart the service to use compatibility updates.";
    }
    if (cause.status === 422) {
      if (kind === "import") return "Couldn’t accept this update. Choose the latest signed file from LLMRelay.";
      if (kind === "refresh") return "Couldn’t download a verified update. Check your connection or import a signed file.";
    }
  }
  return kind === "status"
    ? "Couldn’t read compatibility information. Check the service and reload status."
    : "Couldn’t confirm this change. Reload status before trying again.";
}

export function CompatibilityUpdates({ onApplied }: { onApplied: () => void }) {
  const [status, setStatus] = useState<CompatibilityUpdateStatus>();
  const [busy, setBusy] = useState(false);
  const [notice, setNotice] = useState("");
  const [error, setError] = useState("");
  const fileInput = useRef<HTMLInputElement>(null);
  const running = useRef<AbortController | null>(null);
  useEffect(() => () => running.current?.abort(), []);

  async function run(request: CompatibilityRequest) {
    if (running.current) return;
    setNotice("");
    setError("");
    if (request.kind === "import" && (!request.file.size || request.file.size > 512 * 1024)) {
      setError("Choose a signed file up to 512 KB that isn’t empty.");
      return;
    }
    const controller = new AbortController();
    running.current = controller;
    setBusy(true);
    try {
      const next = await providerCompatibility(request, controller.signal);
      if (controller.signal.aborted) return;
      setStatus(next);
      if (request.kind === "refresh" || request.kind === "import" || status && status.sequence !== next.sequence) {
        onApplied();
        if (!next.problem && !next.expired) {
          const result = request.kind === "import" ? "Update imported." : "Compatibility checked.";
          setNotice(result + " Inspect providers again. Verify affected projects before starting new sessions.");
        }
      }
    } catch (cause) {
      if (!controller.signal.aborted) setError(updateFailure(request.kind, cause));
    } finally {
      running.current = null;
      if (!controller.signal.aborted) setBusy(false);
    }
  }

  return (
    <section className="provider-installation" aria-label="Compatibility updates">
      <h3>Compatibility updates</h3>
      <p className="hint">Check which CLI versions LLMRelay supports. Free, with no model requests or CLI installs.</p>
      <div className="button-row">
        <button type="button" disabled={busy} onClick={() => void run({ kind: "refresh" })}>
          Check for compatibility updates
        </button>
        <button type="button" disabled={busy} onClick={() => fileInput.current?.click()}>Import signed update…</button>
        <input
          hidden type="file" accept=".json,application/json" ref={fileInput} aria-label="Signed compatibility update"
          onChange={(event) => {
            const file = event.currentTarget.files?.[0];
            event.currentTarget.value = "";
            if (file) void run({ kind: "import", file });
          }}
        />
        <button type="button" disabled={busy} onClick={() => void run({ kind: "status" })}>
          {status || error ? "Reload status" : "Show update status and settings"}
        </button>
      </div>
      {status && <>
        <p>{status.sequence === null ? "Included with LLMRelay" : "Updated " + localTime(status.updated_at, "date unavailable")}
          {" · "}Last checked {localTime(status.last_checked_at, "never")}
          {status.expires_at && !status.expired && " · Expires " + localTime(status.expires_at)}
        </p>
        {status.expired && <p className="warning">Compatibility information expired {localTime(status.expires_at)}.
          Check for updates or import a current file before using a new CLI version.</p>}
        {status.problem && <p className="warning">{status.problem}</p>}
        <small>Codex versions for conversations · {status.conversation_versions.join(", ") || "None available"}</small>
        <label>
          <input type="checkbox" aria-label="Check automatically each day" checked={status.automatic} disabled={busy}
            onChange={(event) => void run({ kind: "settings", automatic: event.currentTarget.checked })} />
          Check automatically each day
        </label>
      </>}
      <div role="status">{busy ? "Checking compatibility…" : notice}</div>
      {error && <p role="alert" className="warning">{error}</p>}
      <details>
        <summary>How updates work</summary>
        Online checks download signed compatibility information from GitHub. To update offline, import{" "}
        <code>compatibility.signed.json</code> from LLMRelay’s compatibility releases. Offline copies
        can miss withdrawn support. Sign-in and project access stay separate.
      </details>
    </section>
  );
}
