/** Names for the apps Tune knows. Each name is part of the executable name, so a search
 * for the name on the screen finds the row. */
const NAMES: Record<string, string> = {
  "brave.exe": "Brave",
  "chrome.exe": "Chrome",
  "discord.exe": "Discord",
  "firefox.exe": "Firefox",
  "ms-teams.exe": "Teams",
  "msedge.exe": "Edge",
  "opera.exe": "Opera",
  "skype.exe": "Skype",
  "slack.exe": "Slack",
  "spotify.exe": "Spotify",
  "teams.exe": "Teams",
  "vivaldi.exe": "Vivaldi",
  "vlc.exe": "VLC",
  "zoom.exe": "Zoom",
};

/** ponytail: no name or icon from the executable file. An unknown app shows its file name. */
export function appName(exe: string) {
  const stem = exe.replace(/\.exe$/, "");
  return NAMES[exe] ?? stem.charAt(0).toUpperCase() + stem.slice(1);
}

/** A colour from a text: the same text always gets the same colour. */
export function hue(text: string) {
  let h = 0;
  for (const c of text) h = (h * 31 + c.charCodeAt(0)) % 360;
  return h;
}
