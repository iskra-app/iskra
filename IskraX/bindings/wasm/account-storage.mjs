// The browser's own origin storage is the boundary here. A non-extractable
// key resists raw export but does not protect against hostile same-origin code.

const FORMAT = 1;
const MAX_SNAPSHOT = 16 * 1024 * 1024;
const KEYS = 'keys';
const SNAPSHOTS = 'snapshots';
const encoder = new TextEncoder();

function request(operation) {
  return new Promise((resolve, reject) => {
    operation.onsuccess = () => resolve(operation.result);
    operation.onerror = () => reject(operation.error);
  });
}

function completed(tx) {
  return new Promise((resolve, reject) => {
    tx.oncomplete = () => resolve();
    tx.onabort = () => reject(tx.error ?? new DOMException('Storage transaction aborted', 'AbortError'));
  });
}

function associatedData(id, version) {
  if (typeof id !== 'string' || !/^[0-9a-f]{64}$/.test(id)
      || !Number.isSafeInteger(version) || version < 1) {
    throw new TypeError('Invalid account snapshot reference');
  }
  return encoder.encode(JSON.stringify(['Iskra X browser account', FORMAT, id, version]));
}

function verifyRecord(record) {
  if (record.format !== FORMAT || !(record.iv instanceof Uint8Array) || record.iv.length !== 12
      || !(record.ciphertext instanceof ArrayBuffer) || record.ciphertext.byteLength < 16
      || record.ciphertext.byteLength > MAX_SNAPSHOT + 16) {
    throw new DOMException('Invalid account storage format', 'DataError');
  }
}

export class AccountStorage {
  #db;

  constructor(db) {
    this.#db = db;
    db.onversionchange = () => db.close();
  }

  static async open(name) {
    if (!isSecureContext || !crypto.subtle) {
      throw new DOMException('Account storage requires a secure context', 'SecurityError');
    }
    const opening = indexedDB.open(name, FORMAT);
    opening.onupgradeneeded = () => {
      opening.result.createObjectStore(KEYS);
      opening.result.createObjectStore(SNAPSHOTS);
    };
    return new AccountStorage(await request(opening));
  }

  async #record(id) {
    associatedData(id, 1);
    const tx = this.#db.transaction([KEYS, SNAPSHOTS]);
    return Promise.all([
      request(tx.objectStore(KEYS).get(id)),
      request(tx.objectStore(SNAPSHOTS).get(id)),
    ]);
  }

  async load(id) {
    const [key, record] = await this.#record(id);
    if (!record) return null;
    if (!key || key.extractable) {
      throw new DOMException('Account key is unavailable', 'DataError');
    }
    verifyRecord(record);
    const algorithm = { name: 'AES-GCM', iv: record.iv, additionalData: associatedData(id, record.version) };
    const bytes = await crypto.subtle.decrypt(algorithm, key, record.ciphertext);
    return { version: record.version, bytes: new Uint8Array(bytes) };
  }

  async store(id, previous, bytes) {
    const version = previous + 1;
    const aad = associatedData(id, version);
    if (!(bytes instanceof Uint8Array) || bytes.byteLength > MAX_SNAPSHOT) {
      throw new TypeError('Invalid account snapshot size');
    }
    const [storedKey, storedRecord] = await this.#record(id);
    if ((storedRecord?.version ?? 0) !== previous) return false;
    if ((storedRecord && !storedKey) || storedKey?.extractable) {
      throw new DOMException('Account key is unavailable', 'DataError');
    }
    const key = storedKey ?? await crypto.subtle.generateKey({ name: 'AES-GCM', length: 256 }, false, ['encrypt', 'decrypt']);
    const iv = crypto.getRandomValues(new Uint8Array(12));
    const ciphertext = await crypto.subtle.encrypt({ name: 'AES-GCM', iv, additionalData: aad }, key, bytes);

    // Recheck existence and revision within the same write transaction. The
    // encryption may await another tab, but the CAS cannot overwrite it.
    const tx = this.#db.transaction([KEYS, SNAPSHOTS], 'readwrite', { durability: 'strict' });
    const done = completed(tx);
    const snapshots = tx.objectStore(SNAPSHOTS);
    const keys = tx.objectStore(KEYS);
    let updated = false;
    const snapshotCheck = snapshots.get(id);
    const keyCheck = keys.getKey(id);
    keyCheck.onsuccess = () => {
      if ((snapshotCheck.result?.version ?? 0) !== previous
          || Boolean(keyCheck.result) !== Boolean(storedKey)) return;
      if (!storedKey) keys.add(key, id);
      snapshots.put({ format: FORMAT, version, iv, ciphertext }, id);
      updated = true;
    };
    await done;
    return updated;
  }

  close() {
    this.#db.close();
  }
}
