/** Made-up data. Your app gets its own from a server. */
export type Kind = "images" | "videos" | "documents";
/** What a source counts. Five numbers still fit one line. */
export type Counted = Kind | "archives" | "other";
export interface Item { id: string; name: string; kind: Kind; bytes: number; at: number; owner: string; album: string; hue: number; problem?: string }

const HOUR = 3_600_000;
const START = Date.now();
const OWNERS = ["Alex Park", "Robin Diaz", "Sam Okafor", "Kim Larsen"];
const ALBUMS = [["Coast walk", "images", "jpg"], ["Product tour", "videos", "mp4"], ["City at night", "images", "png"], ["Quarterly report", "documents", "pdf"],
  ["Mountain trail", "images", "jpg"], ["Interview", "videos", "mp4"], ["Meeting notes", "documents", "docx"]] as const;

export const ITEMS: readonly Item[] = Array.from({ length: 640 }, (_, i) => {
  const [album, kind, extension] = ALBUMS[Math.floor(i / 9) % ALBUMS.length];
  const size = { images: 3.1e6, videos: 184e6, documents: 420e3 }[kind];
  return { id: String(i + 1), name: `${album} ${String(i % 9 + 1).padStart(2, "0")}.${extension}`, kind, album, owner: OWNERS[Math.floor(i / 9) % 4],
    bytes: Math.round(size * (.6 + (i * 37 % 80) / 100)), at: START - (i * 5 + 1) * HOUR, hue: (Math.floor(i / 9) * 67 + i % 9 * 9) % 360, problem: i % 23 === 7 ? "Damaged" : undefined };
});

export type SourceState = "syncing" | "stopped" | "failed" | "ready";
export interface Source { id: string; name: string; about: string; origin: string; state: SourceState; total: number; done: number; step?: readonly [number, number]; counts: Record<Counted, number>; fresh?: number }
export const SOURCES: readonly Source[] = [
  { id: "a", name: "team.marketing.campaigns.spring", about: "Pictures and films for the spring campaign", origin: "Main account", state: "syncing", total: 412_800, done: 268_300, step: [18_400, 52_000], counts: { images: 161_080, videos: 4_210, documents: 912, archives: 38, other: 1_204 }, fresh: 184 },
  { id: "b", name: "team.research.interviews", about: "Recorded interviews with notes", origin: "Main account, Backup account", state: "ready", total: 9_161, done: 9_161, counts: { images: 0, videos: 1_204, documents: 7_957, archives: 0, other: 0 } },
  { id: "c", name: "archive.photos.landscape", about: "Everything before this year", origin: "Backup account", state: "stopped", total: 88_400, done: 30_900, counts: { images: 30_880, videos: 20, documents: 0, archives: 12, other: 0 } },
  { id: "d", name: "team.support.handbook", about: "The handbook and its translations", origin: "Main account", state: "failed", total: 1_320, done: 640, step: [640, 1_320], counts: { images: 210, videos: 0, documents: 430, archives: 0, other: 3 } },
];

export type TaskState = "running" | "queued" | "paused" | "failed" | "done";
export interface Task { id: string; name: string; about: string; state: TaskState; bytes: number; done: number; error?: string }
export const TASKS: readonly Task[] = [
  { id: "1", name: "Product tour 04.mp4", about: "Copy to this device", state: "running", bytes: 1.84e9, done: .42e9 },
  { id: "2", name: "Coast walk, 9 pictures", about: "Copy to this device", state: "queued", bytes: 28.4e6, done: 0 },
  { id: "3", name: "Interview 02.mp4", about: "Convert for phones", state: "queued", bytes: 212e6, done: 0 },
  { id: "4", name: "City at night, 9 pictures", about: "Copy to this device", state: "paused", bytes: 31e6, done: 12e6 },
  { id: "5", name: "Quarterly report 03.pdf", about: "Copy to this device", state: "failed", bytes: 512e3, done: 0, error: "The folder is full. Free some space, then try again." },
  { id: "6", name: "Meeting notes 01.docx", about: "Copy to this device", state: "done", bytes: 388e3, done: 388e3 },
];
