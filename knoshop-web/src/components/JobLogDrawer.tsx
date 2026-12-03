import { useEffect, useRef, useState } from 'react';
import { Button, Drawer, Space, Tag, Typography } from 'antd';
import type { JobInfo, LogEvent } from '@knoshop/contracts';
import { api, streamJobLogs } from '../services/api';

const statusColor: Record<string, string> = {
  queued: 'default', running: 'processing', succeeded: 'success', failed: 'error', cancelled: 'warning'
};

export function JobLogDrawer({
  jobId,
  open,
  onClose
}: {
  jobId?: string;
  open: boolean;
  onClose: () => void;
}) {
  const [lines, setLines] = useState<LogEvent[]>([]);
  const [job, setJob] = useState<JobInfo>();
  const bottomRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    if (!open || !jobId) return;
    setLines([]);
    api.job(jobId).then(setJob).catch(() => undefined);
    const source = streamJobLogs(
      jobId,
      (line) => setLines((prev) => [...prev.slice(-4999), line]),
      () => api.job(jobId).then(setJob).catch(() => undefined)
    );
    return () => source.close();
  }, [jobId, open]);

  useEffect(() => {
    bottomRef.current?.scrollIntoView({ behavior: 'smooth' });
  }, [lines]);

  return (
    <Drawer
      title={
        <Space>
          <span>作业日志</span>
          {job ? <Tag color={statusColor[job.status]}>{job.status}</Tag> : null}
          <Typography.Text type="secondary" copyable>{jobId}</Typography.Text>
        </Space>
      }
      width={780}
      open={open}
      onClose={onClose}
      extra={
        job && ['failed', 'queued', 'running'].includes(job.status) ? (
          <Button danger={job.status === 'running'} onClick={() => jobId && api.cancelJob(jobId).then(setJob)}>
            取消作业
          </Button>
        ) : null
      }
    >
      {job?.error ? <Typography.Text type="danger">{job.error}</Typography.Text> : null}
      <div style={{ background: '#0f172a', color: '#cbd5e1', padding: 12, borderRadius: 8, fontFamily: 'monospace', fontSize: 12, maxHeight: 520, overflow: 'auto' }}>
        {lines.map((line) => (
          <div key={line.seq} style={{ color: line.level === 'error' ? '#f87171' : line.stream === 'stderr' ? '#fbbf24' : undefined }}>
            <span style={{ opacity: 0.5 }}>#{line.seq} </span>{line.line}
          </div>
        ))}
        <div ref={bottomRef} />
      </div>
    </Drawer>
  );
}
