import type { FastifyReply } from 'fastify';
import type { ApiErrorBody, KshopErrorCode } from '@knoshop/contracts';
import { randomUUID } from 'node:crypto';

export class AppError extends Error {
  constructor(
    public readonly status: number,
    public readonly code: KshopErrorCode | string,
    message: string,
    public readonly details: Record<string, unknown> = {}
  ) {
    super(message);
  }
}

export function sendError(reply: FastifyReply, error: unknown): void {
  const appError = error instanceof AppError
    ? error
    : new AppError(500, 'KSH-5000', error instanceof Error ? error.message : 'internal error');

  const body: ApiErrorBody = {
    code: appError.code,
    message: appError.message,
    details: appError.details,
    traceId: randomUUID()
  };
  void reply.status(appError.status).send(body);
}

export function wrapAsync<T>(
  handler: (...args: never[]) => Promise<T>
): (...args: never[]) => Promise<T> {
  return handler;
}
