import { Algorithm, hash, verify } from '@node-rs/argon2';
import {
  createCipheriv,
  createDecipheriv,
  createHash,
  randomBytes,
  timingSafeEqual
} from 'node:crypto';
import { existsSync, readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';

export async function hashPassword(password: string): Promise<string> {
  return hash(password, {
    algorithm: Algorithm.Argon2id,
    memoryCost: 64 * 1024,
    timeCost: 3,
    parallelism: 1
  });
}

export async function verifyPassword(stored: string, password: string): Promise<boolean> {
  try {
    return await verify(stored, password);
  } catch {
    return false;
  }
}

export function tokenHash(token: string): string {
  return createHash('sha256').update(token).digest('hex');
}

export function newToken(): string {
  return randomBytes(32).toString('base64url');
}

export interface SecretBox {
  encrypt(plain: string): string;
  decrypt(cipher: string): string;
}

export function createSecretBox(dataDir: string): SecretBox {
  const keyFile = join(dataDir, 'master.key');
  let key: Buffer;
  if (process.env.KSHOP_MASTER_KEY) {
    key = Buffer.from(process.env.KSHOP_MASTER_KEY, 'base64');
  } else if (existsSync(keyFile)) {
    key = Buffer.from(readFileSync(keyFile, 'utf8').trim(), 'base64');
  } else {
    key = randomBytes(32);
    writeFileSync(keyFile, key.toString('base64'), { mode: 0o600 });
  }
  if (key.length !== 32) throw new Error('master key must be 32 bytes');

  return {
    encrypt(plain: string): string {
      const iv = randomBytes(12);
      const cipher = createCipheriv('aes-256-gcm', key, iv);
      const encrypted = Buffer.concat([cipher.update(plain, 'utf8'), cipher.final()]);
      const tag = cipher.getAuthTag();
      return [iv, tag, encrypted].map((part) => part.toString('base64')).join('.');
    },
    decrypt(value: string): string {
      const [ivPart, tagPart, dataPart] = value.split('.');
      if (!ivPart || !tagPart || !dataPart) throw new Error('invalid secret encoding');
      const decipher = createDecipheriv('aes-256-gcm', key, Buffer.from(ivPart, 'base64'));
      decipher.setAuthTag(Buffer.from(tagPart, 'base64'));
      return Buffer.concat([decipher.update(Buffer.from(dataPart, 'base64')), decipher.final()]).toString('utf8');
    }
  };
}

export function constantTimeEqual(a: string, b: string): boolean {
  const left = Buffer.from(a);
  const right = Buffer.from(b);
  return left.length === right.length && timingSafeEqual(left, right);
}

export class RateLimiter {
  private readonly buckets = new Map<string, number[]>();

  constructor(private readonly limit: number, private readonly windowMs: number) {}

  check(key: string): boolean {
    const now = Date.now();
    const events = (this.buckets.get(key) ?? []).filter((ts) => now - ts < this.windowMs);
    if (events.length >= this.limit) {
      this.buckets.set(key, events);
      return false;
    }
    events.push(now);
    this.buckets.set(key, events);
    return true;
  }

  remaining(key: string): number {
    const now = Date.now();
    const events = (this.buckets.get(key) ?? []).filter((ts) => now - ts < this.windowMs);
    return Math.max(0, this.limit - events.length);
  }
}

export function parseRateLimit(value: string): { limit: number; windowMs: number } {
  const match = /^(\d+)\/(\d+)([smh])$/.exec(value);
  if (!match) return { limit: 10, windowMs: 5 * 60_000 };
  const unit = match[3] === 's' ? 1000 : match[3] === 'm' ? 60_000 : 3_600_000;
  return { limit: Number(match[1]), windowMs: Number(match[2]) * unit };
}
