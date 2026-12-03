import type { FastifyInstance, FastifyRequest, FastifyReply } from 'fastify';
import type { JobEvent, JobService } from '../core/job.js';
import type { LogEvent, StateEvent } from '@knoshop/contracts';
import { AppError } from '../errors.js';

export function registerSseRoute(app: FastifyInstance, jobs: JobService): void {
  app.get('/api/jobs/:id/stream', async (request: FastifyRequest, reply: FastifyReply) => {
    const { id } = request.params as { id: string };
    if (!jobs.get(id)) throw new AppError(404, 'KSH-4040', 'job not found', { jobId: id });

    const header = request.headers['last-event-id'];
    const afterSeq = Number(Array.isArray(header) ? header[0] : header ?? jobs.lastSeq(id)) || 0;

    reply.hijack();
    reply.raw.writeHead(200, {
      'Content-Type': 'text/event-stream; charset=utf-8',
      'Cache-Control': 'no-cache, no-transform',
      Connection: 'keep-alive',
      'X-Accel-Buffering': 'no'
    });

    const writeLog = (event: LogEvent) => {
      reply.raw.write(`event: log\nid: ${event.seq}\ndata: ${JSON.stringify(event)}\n\n`);
    };
    const writeState = (event: StateEvent) => {
      reply.raw.write(`event: state\ndata: ${JSON.stringify(event)}\n\n`);
    };

    for (const log of jobs.logs(id, afterSeq)) writeLog(log);

    const unsubscribe = jobs.subscribe((event: JobEvent) => {
      if (event.jobId !== id || reply.raw.destroyed) return;
      if (event.type === 'log') writeLog(event.data as LogEvent);
      else writeState(event.data as StateEvent);
    });

    const keepalive = setInterval(() => {
      if (!reply.raw.destroyed) reply.raw.write(': keepalive\n\n');
    }, 15_000);
    keepalive.unref();

    request.raw.on('close', () => {
      clearInterval(keepalive);
      unsubscribe();
    });
  });
}
