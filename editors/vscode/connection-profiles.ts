import { randomUUID } from "node:crypto";
import { isIPv6 } from "node:net";

const STATE_KEY = "postgresViz.connectionProfiles";

export interface WorkspaceStateLike {
  get<T>(key: string): T | undefined;
  update(key: string, value: unknown): PromiseLike<void>;
}

export interface SecretStorageLike {
  get(key: string): PromiseLike<string | undefined>;
  store(key: string, value: string): PromiseLike<void>;
  delete(key: string): PromiseLike<void>;
}

export interface ConnectionProfile {
  id: string;
  name: string;
  createdAt: number;
  updatedAt: number;
}

interface ProfileState {
  activeId?: string;
  profiles: ConnectionProfile[];
}

export interface ActiveConnection {
  profile: ConnectionProfile;
  conn: string;
}

export class ConnectionProfileStore {
  private mutations: Promise<void> = Promise.resolve();

  constructor(
    private readonly workspaceState: WorkspaceStateLike,
    private readonly secrets: SecretStorageLike,
    private readonly workspaceId: string,
    private readonly legacySecretKey: string | undefined,
    private readonly previousWorkspaceIds: () => string[] = () => [],
  ) {}

  list(): ConnectionProfile[] {
    return sortedProfiles(this.state().profiles);
  }

  activeProfile(): ConnectionProfile | undefined {
    const state = this.state();
    return state.profiles.find((p) => p.id === state.activeId) ?? sortedProfiles(state.profiles)[0];
  }

  async activeConnection(): Promise<ActiveConnection | undefined> {
    const profile = this.activeProfile();
    if (!profile) {
      return undefined;
    }
    const conn = await this.secrets.get(this.secretKey(profile.id));
    return conn ? { profile, conn } : undefined;
  }

  async connection(profileId: string): Promise<string | undefined> {
    return this.secrets.get(this.secretKey(profileId));
  }

  async save(name: string, conn: string, profileId?: string): Promise<ConnectionProfile> {
    return this.enqueueMutation(() => this.saveNow(name, conn, profileId));
  }

  async setActive(profileId: string): Promise<void> {
    return this.enqueueMutation(async () => {
      const state = this.state();
      if (!state.profiles.some((p) => p.id === profileId)) {
        return;
      }
      await this.writeState({ ...state, activeId: profileId });
    });
  }

  async delete(profileId: string): Promise<void> {
    return this.enqueueMutation(async () => {
      const state = this.state();
      const profiles = state.profiles.filter((p) => p.id !== profileId);
      const key = this.secretKey(profileId);
      const previousConnection = await this.secrets.get(key);
      await this.secrets.delete(key);
      const activeId = profiles.some((p) => p.id === state.activeId)
        ? state.activeId
        : sortedProfiles(profiles)[0]?.id;
      try {
        await this.writeState({ profiles, activeId });
      } catch (stateError) {
        if (previousConnection !== undefined) {
          try {
            await this.secrets.store(key, previousConnection);
          } catch (rollbackError) {
            throw new AggregateError(
              [stateError, rollbackError],
              "failed to delete connection profile and restore its secret",
            );
          }
        }
        throw stateError;
      }
    });
  }

  async migrateLegacy(defaultName = "Default"): Promise<void> {
    return this.enqueueMutation(async () => {
      const previousWorkspaceIds = this.previousWorkspaceIds();
      for (const { id } of this.state().profiles) {
        for (const folder of previousWorkspaceIds) {
          const oldKey = this.secretKey(id, folder);
          const connection = await this.secrets.get(oldKey);
          if (connection === undefined) {
            continue;
          }
          const key = this.secretKey(id);
          if ((await this.secrets.get(key)) === undefined) {
            await this.secrets.store(key, connection);
          }
          await this.secrets.delete(oldKey);
        }
      }
      if (!this.legacySecretKey) {
        return;
      }
      // A saved empty list means the user has forgotten their profiles.
      const legacy = await this.secrets.get(this.legacySecretKey);
      if (!legacy) {
        return;
      }
      if (!this.hasSavedProfiles()) {
        await this.saveNow(defaultName, legacy);
      }
      await this.secrets.delete(this.legacySecretKey);
    });
  }

  async legacyFolders(folderIds: string[]): Promise<string[]> {
    if (this.hasSavedProfiles()) {
      return [];
    }
    const available = await Promise.all(
      folderIds.map(async (id) => ((await this.secrets.get(legacyConnectionKey(id))) ? id : "")),
    );
    return available.filter(Boolean);
  }

  async copyLegacyConnection(folderId: string): Promise<ActiveConnection | undefined> {
    return this.enqueueMutation(async () => {
      if (this.hasSavedProfiles()) {
        return this.activeConnection();
      }
      const conn = await this.secrets.get(legacyConnectionKey(folderId));
      if (!conn) {
        return undefined;
      }
      const profile = await this.saveNow("Default", conn);
      return { profile, conn };
    });
  }

  private hasSavedProfiles(): boolean {
    return Array.isArray(this.workspaceState.get<Partial<ProfileState>>(STATE_KEY)?.profiles);
  }

  private async saveNow(
    name: string,
    conn: string,
    profileId?: string,
  ): Promise<ConnectionProfile> {
    const state = this.state();
    const now = Date.now();
    const existing = profileId ? state.profiles.find((p) => p.id === profileId) : undefined;
    const profile: ConnectionProfile = existing
      ? { ...existing, name, updatedAt: now }
      : {
          id: randomUUID(),
          name,
          createdAt: now,
          updatedAt: now,
        };
    const profiles = existing
      ? state.profiles.map((p) => (p.id === profile.id ? profile : p))
      : [...state.profiles, profile];

    const key = this.secretKey(profile.id);
    const previousConnection = await this.secrets.get(key);
    await this.secrets.store(key, conn);
    try {
      await this.writeState({ profiles, activeId: profile.id });
    } catch (stateError) {
      try {
        if (previousConnection === undefined) {
          await this.secrets.delete(key);
        } else {
          await this.secrets.store(key, previousConnection);
        }
      } catch (rollbackError) {
        throw new AggregateError(
          [stateError, rollbackError],
          "failed to save connection profile and restore its secret",
        );
      }
      throw stateError;
    }

    return profile;
  }

  private enqueueMutation<T>(operation: () => Promise<T>): Promise<T> {
    const result = this.mutations.then(operation, () => operation());
    this.mutations = result.then(
      () => undefined,
      () => undefined,
    );
    return result;
  }

  private state(): ProfileState {
    const raw = this.workspaceState.get<Partial<ProfileState>>(STATE_KEY);
    return {
      activeId: nonEmptyTrimmedString(raw?.activeId),
      profiles: Array.isArray(raw?.profiles) ? normalizeProfiles(raw.profiles) : [],
    };
  }

  private async writeState(state: ProfileState): Promise<void> {
    await this.workspaceState.update(STATE_KEY, state);
  }

  private secretKey(profileId: string, workspaceId = this.workspaceId): string {
    return `postgresViz.connectionProfile:${workspaceId}:${profileId}`;
  }
}

export function legacyConnectionKey(folderId: string): string {
  return "postgresViz.connectionString:" + folderId;
}

function decodeConnectionComponent(raw: string): string {
  const trimmed = raw.replace(/^ +| +$/g, "");
  if (/ |%00|%(?![\da-f]{2})/i.test(trimmed)) {
    throw new Error("Invalid URL component");
  }
  return trimmed.replace(/(?:%[\da-f]{2})+/gi, (escaped) =>
    Buffer.from(escaped.replaceAll("%", ""), "hex").toString("utf8"),
  );
}

export function parseConnectionUrl(conn: string) {
  const scheme = /^postgres(?:ql)?:\/\//.exec(conn);
  if (!scheme || conn.includes("\0")) {
    return;
  }

  let url = conn.slice(scheme[0].length);
  try {
    // As in pgx, only a slash ends the search for a userinfo terminator.
    const userInfo = /^[^@/]*@/.exec(url);
    if (userInfo) {
      const credentials = userInfo[0].slice(0, -1);
      const separator = credentials.indexOf(":");
      decodeConnectionComponent(separator < 0 ? credentials : credentials.slice(0, separator));
      if (separator >= 0) {
        decodeConnectionComponent(credentials.slice(separator + 1));
      }
      url = url.slice(userInfo[0].length);
    }

    // Brackets delimit a nonempty host without requiring a valid IPv6 address.
    const endpoint = /(?:\[([^\]]+)\]|((?!\[)[^:/?,]*))(?::([^/?,]*))?(?=$|[,/?])/y;
    const rawHosts: string[] = [];
    const rawPorts: string[] = [];
    for (;;) {
      const parts = endpoint.exec(url);
      if (!parts) {
        return;
      }
      const [, bracketedHost, hostname, port = ""] = parts;
      rawHosts.push(bracketedHost ?? hostname ?? "");
      rawPorts.push(port);
      if (url[endpoint.lastIndex] !== ",") {
        break;
      }
      endpoint.lastIndex++;
    }
    // pgx treats hashes as ordinary component data.
    const [, path, query = ""] = /^(?:\/([^?]*))?(?:\?([\s\S]*))?$/.exec(
      url.slice(endpoint.lastIndex),
    )!;
    let hostList = decodeConnectionComponent(rawHosts.join(","));
    let portList = decodeConnectionComponent(rawPorts.join(","));
    let database = path ? decodeConnectionComponent(path) : undefined;
    // pgx treats "+" literally, permits a trailing "&", and uses the last query value.
    const pairs = query.split("&");
    if (pairs.at(-1) === "") {
      pairs.pop();
    }
    for (const pair of pairs) {
      const separator = pair.indexOf("=");
      if (separator < 0 || pair.indexOf("=", separator + 1) >= 0) {
        return;
      }
      const key = decodeConnectionComponent(pair.slice(0, separator));
      const value = decodeConnectionComponent(pair.slice(separator + 1));
      if (key === "host") {
        hostList = value;
      } else if (key === "port") {
        portList = value;
      } else if (key === "database" || key === "dbname") {
        database = value;
      }
    }

    const hosts = hostList.split(",");
    const ports = portList.split(",");
    if (ports.length > 1 && ports.length !== hosts.length) {
      return;
    }
    if (
      ports.some(
        (port) => port && (!/^\d+$/.test(port) || Number(port) < 1 || Number(port) > 65535),
      )
    ) {
      return;
    }

    return { hosts, database };
  } catch {
    return;
  }
}

export function defaultProfileName(conn: string): string {
  const url = parseConnectionUrl(conn);
  if (!url) {
    return "Default";
  }
  const hosts = url.hosts.map((host) => (isIPv6(host) ? `[${host}]` : host)).join(",");
  return `${url.database ?? "postgres"}@${hosts || "localhost"}`;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null;
}

function timestampOr(value: unknown, fallback: number): number {
  return typeof value === "number" && Number.isFinite(value) ? value : fallback;
}

function nonEmptyTrimmedString(value: unknown): string | undefined {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed ? trimmed : undefined;
}

function sortedProfiles(profiles: ConnectionProfile[]): ConnectionProfile[] {
  return [...profiles].sort((a, b) => a.name.localeCompare(b.name));
}

function normalizeProfiles(values: unknown[]): ConnectionProfile[] {
  const profiles = new Map<string, ConnectionProfile>();
  for (const value of values) {
    const profile = normalizeProfile(value);
    if (profile && !profiles.has(profile.id)) {
      profiles.set(profile.id, profile);
    }
  }
  return [...profiles.values()];
}

function normalizeProfile(value: unknown): ConnectionProfile | undefined {
  if (!isRecord(value)) {
    return undefined;
  }
  const id = nonEmptyTrimmedString(value.id);
  const name = nonEmptyTrimmedString(value.name);
  if (!id || !name) {
    return undefined;
  }
  const createdAt = timestampOr(value.createdAt, 0);
  return {
    id,
    name,
    createdAt,
    updatedAt: timestampOr(value.updatedAt, createdAt),
  };
}
