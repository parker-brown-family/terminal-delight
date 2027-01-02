// The words a person reads on the restart chart. Used with the pstack
// /statechart skill: states are what the session looks like from outside,
// arrows are what happens, as it happens.
const tab = (t: any) => (Number(t) === 3 ? "the shell's tab" : `agent ${t}'s tab`);

export const title = "A session coming back after a restart";

export const state = (v: any) => {
  const host = v.gen === 0 ? "No host" : "A host running";
  if (v.win.st === 0) return `${host}, no window`;
  if (v.win.st < 4) return `${host}, a window restoring ${tab(v.win.st)}`;
  if (v.win.st < 6) return `${host}, a window writing its files`;
  return v.win.gen === 0 ? "A window on its own" : `${host}, a window up`;
};

export const group = (v: any) =>
  v.win.st === 0 ? "Closed" : v.win.st < 6 ? "Restoring" : "Open";

export const colors = { Closed: "gray", Restoring: "blue", Open: "teal" };

export const step = (action: string, from: any, to: any) => {
  switch (action) {
    case "OpenOnHost":
      return "a window opens";
    case "OpenAlone":
      return "a window opens with no host";
    case "HostStarts":
      return "a host starts, counting from 1";
    case "Build":
      return `it restores ${tab(from.win.st)}`;
    case "WriteRest":
      return "it writes who is asleep";
    case "WriteLayout":
      return "it writes the tabs";
    case "Checkpoint":
      return "the host writes what it knows into the tabs' file";
    case "Sleep":
      return "an agent is put to sleep";
    case "Wake":
      return "you press a key in a sleeping tab";
    case "WakeAlone":
      return "you press a key in a sleeping tab";
    case "CloseShell":
      return "you close the shell's tab";
    case "WindowDies":
      return "the window dies";
    case "HostDies":
      return "the host dies, and everything in it";
  }
  return action;
};
