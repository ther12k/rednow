/**
 * Compute the next editor tab state only after the user confirms discarding changes.
 * @template {{ path: string, name: string, isDirty: boolean }} T
 * @param {T[]} tabs
 * @param {string | null} activePath
 * @param {string} path
 * @param {(message: string) => boolean} confirmDiscard
 * @returns {{ tabs: T[], activePath: string | null } | null}
 */
export function closeEditorTab(tabs, activePath, path, confirmDiscard) {
  const tab = tabs.find(candidate => candidate.path === path);
  if (!tab) return null;

  if (tab.isDirty && !confirmDiscard(`Discard unsaved changes to "${tab.name}"?`)) {
    return null;
  }

  const remaining = tabs.filter(candidate => candidate.path !== path);
  return {
    tabs: remaining,
    activePath: activePath === path ? remaining.at(-1)?.path ?? null : activePath,
  };
}
