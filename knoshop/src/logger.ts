import pino from 'pino';

export const logger = pino({
  level: process.env.LOG_LEVEL ?? 'info',
  formatters: {
    level: (label) => ({ level: label })
  },
  redact: {
    paths: [
      'password',
      'secret',
      'secretEnc',
      '*.password',
      '*.secret',
      'req.headers.authorization',
      'req.headers.cookie',
      'req.headers.x-api-key'
    ],
    censor: '[REDACTED]'
  }
});

export function logError(error: unknown, context: Record<string, unknown> = {}): void {
  logger.error({ ...context, err: error instanceof Error ? error.message : String(error) }, 'operation failed');
}
