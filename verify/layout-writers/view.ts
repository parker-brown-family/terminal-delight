// The words a person reads on the layout-writers chart (pstack /statechart).
export const title = "The session file, a person restoring a backup, and the host's clocks";

const file = (v: any) =>
  v.disk === "restore" ? "the restored backup" : v.disk === "window" ? "the window's save" : "the old layout";

export const state = (v: any) => {
  if (v.harm === "revertedSeen") return "The host wrote over a restore it could see";
  if (v.harm === "reverted") return "A restore landed mid-write and was lost";
  if (v.idle === "gone") return `Host stopped; file holds ${file(v)}`;
  if (v.idle === "deciding" || v.ck === "deciding") return `Host writing; file holds ${file(v)}`;
  return `File holds ${file(v)}`;
};

export const group = (v: any) =>
  v.harm !== "none" ? "Lost" : v.idle === "gone" ? "Stopped" : "Running";

export const colors = { Running: "teal", Stopped: "tan", Lost: "yellow" };

export const step = (action: string, from: any, to: any) => {
  switch (action) {
    case "Restore":
      return "a person copies a backup over the file";
    case "WindowSave":
      return "a window saves its live tree";
    case "CkAdopt":
      return to.layout !== from.layout ? "the checkpoint sees a foreign write and adopts it" : "the checkpoint looks: nothing new";
    case "CkDecide":
      return "the checkpoint starts its write";
    case "CkWrite":
      return "the checkpoint writes";
    case "IdleDecide":
      return "twelve idle hours are up: the host starts its last write";
    case "IdleWrite":
      return "the host writes and stops";
  }
  return action;
};
