import { useEffect, useRef, useState, type DragEvent, type FormEvent } from "react";
import {
  FileArchive,
  FolderGit2,
  FolderOpen,
  FolderPlus,
  Globe,
  HardDrive,
  KeyRound,
  Loader2,
  Lock,
  Trash2,
  Upload,
  X,
} from "lucide-react";
import { api } from "../api";
import type {
  GitCredentialPublic,
  JobVisibility,
  ProjectSourceKind,
  ProjectSummary,
} from "../types";
import {
  batchUploadFiles,
  formatBytes,
  prepareFilesFromDataTransfer,
  prepareFilesFromFileList,
  type PreparedUploadFile,
} from "../utils/projectUpload";

interface Props {
  open: boolean;
  defaultVisibility?: JobVisibility;
  onClose: () => void;
  onCreated: (project: ProjectSummary) => void;
  onOpenGitAuthSettings: () => void;
}

export function CreateProjectModal({
  open,
  defaultVisibility = "shared",
  onClose,
  onCreated,
  onOpenGitAuthSettings,
}: Props) {
  const [name, setName] = useState("");
  const [description, setDescription] = useState("");
  const [sourceKind, setSourceKind] = useState<ProjectSourceKind>("upload");
  const [visibility, setVisibility] = useState<JobVisibility>(defaultVisibility);
  const [defaultBranch, setDefaultBranch] = useState("");

  // Git clone fields
  const [repoUrl, setRepoUrl] = useState("");
  const [credentialId, setCredentialId] = useState("");
  const [gitCreds, setGitCreds] = useState<GitCredentialPublic[]>([]);

  // Local path field
  const [localPath, setLocalPath] = useState("");

  // Upload files state
  const [preparedFiles, setPreparedFiles] = useState<PreparedUploadFile[]>([]);
  const [dragging, setDragging] = useState(false);
  const [preparingFiles, setPreparingFiles] = useState(false);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const folderInputRef = useRef<HTMLInputElement | null>(null);

  const [submitting, setSubmitting] = useState(false);
  const [progressText, setProgressText] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    setVisibility(defaultVisibility);
    void api
      .listGitCredentials()
      .then(setGitCreds)
      .catch(() => {});
  }, [open, defaultVisibility]);

  if (!open) return null;

  const totalBytes = preparedFiles.reduce((acc, f) => acc + f.size, 0);

  const mergePreparedFiles = (incoming: PreparedUploadFile[]) => {
    setPreparedFiles((prev) => {
      const byPath = new Map<string, PreparedUploadFile>();
      for (const f of prev) byPath.set(f.path, f);
      for (const f of incoming) byPath.set(f.path, f);
      return Array.from(byPath.values()).sort((a, b) => a.path.localeCompare(b.path));
    });
  };

  const handleFilePick = async (files: FileList | null, isFolder: boolean) => {
    if (!files || files.length === 0) return;
    setPreparingFiles(true);
    setError(null);
    try {
      const prepared = await prepareFilesFromFileList(files, {
        stripTopFolder: isFolder,
        extractZips: !isFolder,
      });
      mergePreparedFiles(prepared);
      // Infer project name from folder or zip filename if name is blank
      if (!name.trim()) {
        const first = files[0];
        const rel = (first as File & { webkitRelativePath?: string }).webkitRelativePath;
        if (isFolder && rel?.includes("/")) {
          setName(rel.split("/")[0]);
        } else if (!isFolder && files.length === 1 && first.name.toLowerCase().endsWith(".zip")) {
          setName(first.name.replace(/\.zip$/i, ""));
        }
      }
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to read selected files");
    } finally {
      setPreparingFiles(false);
    }
  };

  const handleDrop = async (e: DragEvent<HTMLDivElement>) => {
    e.preventDefault();
    setDragging(false);
    setPreparingFiles(true);
    setError(null);
    try {
      const prepared = await prepareFilesFromDataTransfer(e.dataTransfer);
      mergePreparedFiles(prepared);
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to process dropped files");
    } finally {
      setPreparingFiles(false);
    }
  };

  const handleRepoUrlChange = (val: string) => {
    setRepoUrl(val);
    if (!name.trim()) {
      const cleaned = val.trim().replace(/\/+$/, "").replace(/\.git$/i, "");
      const last = cleaned.split(/[/:]/).filter(Boolean).pop();
      if (last && last.length <= 60) {
        setName(last);
      }
    }
  };

  const resetAndClose = () => {
    setName("");
    setDescription("");
    setRepoUrl("");
    setCredentialId("");
    setLocalPath("");
    setDefaultBranch("");
    setPreparedFiles([]);
    setError(null);
    setProgressText(null);
    onClose();
  };

  const handleSubmit = async (e: FormEvent) => {
    e.preventDefault();
    setError(null);
    const trimmedName = name.trim();
    if (!trimmedName) {
      setError("Please enter a project name.");
      return;
    }
    if (sourceKind === "git_clone" && !repoUrl.trim()) {
      setError("Please enter a Git repository URL to clone.");
      return;
    }
    if (sourceKind === "local_path" && !localPath.trim()) {
      setError("Please enter a local directory path.");
      return;
    }

    setSubmitting(true);
    try {
      const batches = sourceKind === "upload" ? batchUploadFiles(preparedFiles) : [];
      const initialFiles = batches.length > 0 ? batches[0] : [];

      setProgressText(
        sourceKind === "git_clone"
          ? "Cloning repository…"
          : batches.length > 1
            ? `Creating project (uploading batch 1/${batches.length})…`
            : "Creating project…"
      );

      const created = await api.createProject({
        name: trimmedName,
        description: description.trim() || undefined,
        source_kind: sourceKind,
        repo_url: sourceKind === "git_clone" ? repoUrl.trim() : undefined,
        credential_id: sourceKind === "git_clone" && credentialId ? credentialId : undefined,
        local_path: sourceKind === "local_path" ? localPath.trim() : undefined,
        default_branch: defaultBranch.trim() || undefined,
        visibility,
        files: initialFiles,
      });

      // Upload remaining batches if the project has many/large files
      for (let i = 1; i < batches.length; i++) {
        setProgressText(`Uploading batch ${i + 1}/${batches.length}…`);
        await api.uploadProjectFiles(created.id, {
          files: batches[i],
          auto_commit: i === batches.length - 1,
          commit_message: "Initial project upload",
        });
      }

      onCreated(created);
      resetAndClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to create project");
    } finally {
      setSubmitting(false);
      setProgressText(null);
    }
  };

  return (
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/70 p-4 backdrop-blur-sm">
      <div
        role="dialog"
        aria-modal="true"
        aria-label="Create Project"
        className="flex max-h-[92vh] w-full max-w-2xl flex-col overflow-hidden rounded-xl border border-zinc-800 bg-zinc-900 shadow-2xl"
      >
        {/* Header */}
        <div className="flex items-center justify-between border-b border-zinc-800 px-5 py-4">
          <div className="flex items-center gap-2.5">
            <div className="flex h-8 w-8 items-center justify-center rounded-lg bg-amber-500/15 text-amber-400">
              <FolderPlus className="h-4 w-4" />
            </div>
            <div>
              <h2 className="text-base font-semibold text-zinc-100">Create Project</h2>
              <p className="text-xs text-zinc-400">
                Upload files/folders or clone a Git repository, then organize tasks, jobs, and pipelines together.
              </p>
            </div>
          </div>
          <button
            type="button"
            onClick={resetAndClose}
            className="rounded-lg p-1.5 text-zinc-400 hover:bg-zinc-800 hover:text-zinc-100"
          >
            <X className="h-4 w-4" />
          </button>
        </div>

        {/* Form body */}
        <form onSubmit={(e) => void handleSubmit(e)} className="flex min-h-0 flex-1 flex-col">
          <div className="flex-1 space-y-4 overflow-y-auto px-5 py-4">
            {/* Source kind selector */}
            <div>
              <label className="mb-1.5 block text-xs font-medium text-zinc-300">
                Project Source
              </label>
              <div className="grid grid-cols-3 gap-2">
                <button
                  type="button"
                  onClick={() => setSourceKind("upload")}
                  className={`flex items-center gap-2 rounded-lg border px-3 py-2.5 text-left transition ${
                    sourceKind === "upload"
                      ? "border-amber-500/70 bg-amber-500/10 text-amber-200"
                      : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                  }`}
                >
                  <Upload className="h-4 w-4 shrink-0" />
                  <div className="min-w-0">
                    <div className="text-xs font-semibold">Upload Files</div>
                    <div className="truncate text-[10px] opacity-75">Files, folder, .zip, or empty</div>
                  </div>
                </button>
                <button
                  type="button"
                  onClick={() => setSourceKind("git_clone")}
                  className={`flex items-center gap-2 rounded-lg border px-3 py-2.5 text-left transition ${
                    sourceKind === "git_clone"
                      ? "border-amber-500/70 bg-amber-500/10 text-amber-200"
                      : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                  }`}
                >
                  <FolderGit2 className="h-4 w-4 shrink-0" />
                  <div className="min-w-0">
                    <div className="text-xs font-semibold">Clone Git Repo</div>
                    <div className="truncate text-[10px] opacity-75">HTTPS or SSH remote</div>
                  </div>
                </button>
                <button
                  type="button"
                  onClick={() => setSourceKind("local_path")}
                  className={`flex items-center gap-2 rounded-lg border px-3 py-2.5 text-left transition ${
                    sourceKind === "local_path"
                      ? "border-amber-500/70 bg-amber-500/10 text-amber-200"
                      : "border-zinc-800 bg-zinc-950/60 text-zinc-400 hover:border-zinc-700 hover:text-zinc-200"
                  }`}
                >
                  <HardDrive className="h-4 w-4 shrink-0" />
                  <div className="min-w-0">
                    <div className="text-xs font-semibold">Local Directory</div>
                    <div className="truncate text-[10px] opacity-75">Existing path on host</div>
                  </div>
                </button>
              </div>
            </div>

            {/* Name + Visibility */}
            <div className="grid grid-cols-1 gap-3 sm:grid-cols-3">
              <div className="sm:col-span-2">
                <label className="mb-1 block text-xs font-medium text-zinc-300">
                  Project Name *
                </label>
                <input
                  type="text"
                  required
                  value={name}
                  onChange={(e) => setName(e.target.value)}
                  placeholder="e.g. billing-service or Q4 Data Pipeline"
                  className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-sm text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                />
              </div>
              <div>
                <label className="mb-1 block text-xs font-medium text-zinc-300">Visibility</label>
                <div className="flex rounded-lg border border-zinc-800 bg-zinc-950 p-0.5">
                  <button
                    type="button"
                    onClick={() => setVisibility("shared")}
                    className={`flex flex-1 items-center justify-center gap-1 rounded-md py-1.5 text-xs font-medium transition ${
                      visibility === "shared"
                        ? "bg-zinc-800 text-zinc-100"
                        : "text-zinc-500 hover:text-zinc-300"
                    }`}
                  >
                    <Globe className="h-3 w-3" />
                    Team
                  </button>
                  <button
                    type="button"
                    onClick={() => setVisibility("private")}
                    className={`flex flex-1 items-center justify-center gap-1 rounded-md py-1.5 text-xs font-medium transition ${
                      visibility === "private"
                        ? "bg-zinc-800 text-zinc-100"
                        : "text-zinc-500 hover:text-zinc-300"
                    }`}
                  >
                    <Lock className="h-3 w-3" />
                    Private
                  </button>
                </div>
              </div>
            </div>

            {/* Description */}
            <div>
              <label className="mb-1 block text-xs font-medium text-zinc-300">
                Description <span className="text-zinc-500">(optional)</span>
              </label>
              <input
                type="text"
                value={description}
                onChange={(e) => setDescription(e.target.value)}
                placeholder="Brief summary of what this project contains"
                className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
              />
            </div>

            {/* Source-specific section */}
            {sourceKind === "upload" && (
              <div className="space-y-2.5">
                <div className="flex items-center justify-between">
                  <label className="text-xs font-medium text-zinc-300">
                    Project Files <span className="text-zinc-500">(optional — can also upload later)</span>
                  </label>
                  <div className="flex items-center gap-1.5">
                    <input
                      ref={fileInputRef}
                      type="file"
                      multiple
                      className="hidden"
                      onChange={(e) => {
                        void handleFilePick(e.target.files, false);
                        e.target.value = "";
                      }}
                    />
                    <input
                      ref={folderInputRef}
                      type="file"
                      multiple
                      webkitdirectory=""
                      className="hidden"
                      onChange={(e) => {
                        void handleFilePick(e.target.files, true);
                        e.target.value = "";
                      }}
                    />
                    <button
                      type="button"
                      onClick={() => fileInputRef.current?.click()}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-800 px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:border-zinc-600 hover:bg-zinc-700"
                    >
                      <FileArchive className="h-3 w-3 text-amber-400" />
                      Select Files / .zip
                    </button>
                    <button
                      type="button"
                      onClick={() => folderInputRef.current?.click()}
                      className="inline-flex items-center gap-1 rounded-md border border-zinc-700 bg-zinc-800 px-2.5 py-1 text-[11px] font-medium text-zinc-200 hover:border-zinc-600 hover:bg-zinc-700"
                    >
                      <FolderOpen className="h-3 w-3 text-amber-400" />
                      Select Folder
                    </button>
                  </div>
                </div>

                <div
                  onDragOver={(e) => {
                    e.preventDefault();
                    setDragging(true);
                  }}
                  onDragLeave={() => setDragging(false)}
                  onDrop={(e) => void handleDrop(e)}
                  className={`rounded-xl border-2 border-dashed p-5 text-center transition ${
                    dragging
                      ? "border-amber-400 bg-amber-500/10"
                      : "border-zinc-800 bg-zinc-950/60 hover:border-zinc-700"
                  }`}
                >
                  {preparingFiles ? (
                    <div className="flex items-center justify-center gap-2 text-xs text-zinc-300">
                      <Loader2 className="h-4 w-4 animate-spin text-amber-400" />
                      Reading files…
                    </div>
                  ) : (
                    <>
                      <Upload className="mx-auto mb-2 h-6 w-6 text-zinc-500" />
                      <p className="text-xs text-zinc-300">
                        Drag &amp; drop files, an entire folder, or a <code className="text-amber-300">.zip</code> archive here
                      </p>
                      <p className="mt-1 text-[11px] text-zinc-500">
                        Burl initializes a Git repository automatically so jobs get isolated branches, clean diffs, and one-click merge back.
                      </p>
                    </>
                  )}
                </div>

                {preparedFiles.length > 0 && (
                  <div className="rounded-lg border border-zinc-800 bg-zinc-950/80">
                    <div className="flex items-center justify-between border-b border-zinc-800 px-3 py-1.5 text-[11px] text-zinc-400">
                      <span>
                        <strong className="text-zinc-200">{preparedFiles.length}</strong> file
                        {preparedFiles.length === 1 ? "" : "s"} ({formatBytes(totalBytes)})
                      </span>
                      <button
                        type="button"
                        onClick={() => setPreparedFiles([])}
                        className="text-zinc-500 hover:text-rose-400"
                      >
                        Clear all
                      </button>
                    </div>
                    <div className="max-h-36 divide-y divide-zinc-800/60 overflow-y-auto">
                      {preparedFiles.slice(0, 80).map((f) => (
                        <div
                          key={f.path}
                          className="flex items-center justify-between gap-2 px-3 py-1 text-[11px]"
                        >
                          <span className="truncate font-mono text-zinc-300">{f.path}</span>
                          <div className="flex shrink-0 items-center gap-2">
                            <span className="font-mono text-[10px] text-zinc-500">
                              {formatBytes(f.size)}
                            </span>
                            <button
                              type="button"
                              onClick={() =>
                                setPreparedFiles((prev) => prev.filter((x) => x.path !== f.path))
                              }
                              className="text-zinc-600 hover:text-rose-400"
                              title="Remove file"
                            >
                              <Trash2 className="h-3 w-3" />
                            </button>
                          </div>
                        </div>
                      ))}
                      {preparedFiles.length > 80 && (
                        <div className="px-3 py-1.5 text-[11px] text-zinc-500">
                          …and {preparedFiles.length - 80} more files
                        </div>
                      )}
                    </div>
                  </div>
                )}
              </div>
            )}

            {sourceKind === "git_clone" && (
              <div className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/60 p-3.5">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Repository URL *
                  </label>
                  <input
                    type="text"
                    required
                    value={repoUrl}
                    onChange={(e) => handleRepoUrlChange(e.target.value)}
                    placeholder="https://github.com/org/repo.git or git@github.com:org/repo.git"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                  />
                </div>
                <div className="grid grid-cols-1 gap-2.5 sm:grid-cols-2">
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-300">
                      Branch <span className="text-zinc-500">(optional)</span>
                    </label>
                    <input
                      type="text"
                      value={defaultBranch}
                      onChange={(e) => setDefaultBranch(e.target.value)}
                      placeholder="main (auto-detected if empty)"
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                    />
                  </div>
                  <div>
                    <label className="mb-1 block text-xs font-medium text-zinc-300">
                      Git Credential
                    </label>
                    <select
                      value={credentialId}
                      onChange={(e) => setCredentialId(e.target.value)}
                      className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-2.5 py-1.5 text-xs text-zinc-200 focus:border-amber-500/70 focus:outline-none"
                    >
                      <option value="">Auto-match by host</option>
                      {gitCreds.map((c) => (
                        <option key={c.id} value={c.id}>
                          {c.name} ({c.host})
                        </option>
                      ))}
                    </select>
                  </div>
                </div>
                <div className="flex justify-end">
                  <button
                    type="button"
                    onClick={onOpenGitAuthSettings}
                    className="inline-flex items-center gap-1 text-[11px] text-zinc-400 hover:text-amber-300"
                  >
                    <KeyRound className="h-3 w-3" />
                    Manage Git Credentials
                  </button>
                </div>
              </div>
            )}

            {sourceKind === "local_path" && (
              <div className="space-y-3 rounded-lg border border-zinc-800 bg-zinc-950/60 p-3.5">
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Local Directory Path *
                  </label>
                  <input
                    type="text"
                    required
                    value={localPath}
                    onChange={(e) => setLocalPath(e.target.value)}
                    placeholder="/path/to/your/repo"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-2 font-mono text-xs text-zinc-100 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                  />
                </div>
                <div>
                  <label className="mb-1 block text-xs font-medium text-zinc-300">
                    Default Branch <span className="text-zinc-500">(optional)</span>
                  </label>
                  <input
                    type="text"
                    value={defaultBranch}
                    onChange={(e) => setDefaultBranch(e.target.value)}
                    placeholder="Auto-detected from git HEAD"
                    className="w-full rounded-lg border border-zinc-800 bg-zinc-950 px-3 py-1.5 font-mono text-xs text-zinc-200 placeholder-zinc-500 focus:border-amber-500/70 focus:outline-none"
                  />
                </div>
              </div>
            )}

            {error && (
              <div className="rounded-lg border border-rose-500/40 bg-rose-950/40 px-3 py-2 text-xs text-rose-200">
                {error}
              </div>
            )}
          </div>

          {/* Footer */}
          <div className="flex items-center justify-between border-t border-zinc-800 bg-zinc-950/60 px-5 py-3">
            <span className="text-xs text-zinc-400">
              {progressText ??
                (sourceKind === "upload" && preparedFiles.length > 0
                  ? `Ready to upload ${preparedFiles.length} file${preparedFiles.length === 1 ? "" : "s"}`
                  : "")}
            </span>
            <div className="flex items-center gap-2">
              <button
                type="button"
                onClick={resetAndClose}
                disabled={submitting}
                className="rounded-lg border border-zinc-700 px-3.5 py-1.5 text-xs font-medium text-zinc-300 hover:bg-zinc-800 disabled:opacity-50"
              >
                Cancel
              </button>
              <button
                type="submit"
                disabled={submitting || preparingFiles}
                className="inline-flex items-center gap-1.5 rounded-lg bg-amber-500 px-4 py-1.5 text-xs font-semibold text-zinc-950 hover:bg-amber-400 disabled:opacity-50"
              >
                {submitting ? (
                  <Loader2 className="h-3.5 w-3.5 animate-spin" />
                ) : (
                  <FolderPlus className="h-3.5 w-3.5" />
                )}
                {submitting ? "Creating…" : "Create Project"}
              </button>
            </div>
          </div>
        </form>
      </div>
    </div>
  );
}
