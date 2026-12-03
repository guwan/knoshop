import { useEffect, useState } from 'react';
import { Button, Select, Space, Table, Tag, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import type { JobInfo, JobStatus } from '@knoshop/contracts';
import { api } from '../../services/api';
import { AppError } from '../../components/AppError';
import { JobLogDrawer } from '../../components/JobLogDrawer';

const colors: Record<JobStatus, string> = {
  queued: 'default', running: 'processing', succeeded: 'success', failed: 'error', cancelled: 'warning'
};

export function JobsPage() {
  const [jobs, setJobs] = useState<JobInfo[]>([]);
  const [filter, setFilter] = useState<JobStatus | 'all'>('all');
  const [error, setError] = useState<unknown>();
  const [selected, setSelected] = useState<string>();

  const load = () => {
    setError(undefined);
    api.jobs().then(setJobs).catch(setError);
  };
  useEffect(() => {
    load();
    const timer = setInterval(load, 5000);
    return () => clearInterval(timer);
  }, []);

  const columns: ColumnsType<JobInfo> = [
    { title: '作业 ID', dataIndex: 'id', render: (value: string) => <Typography.Text code copyable={{ text: value }}>{value.slice(0, 8)}…</Typography.Text> },
    { title: '目标机', dataIndex: 'serverId', render: (value: string) => value === 'local' ? '本机' : value.slice(0, 8) },
    { title: '服务包', dataIndex: 'packCode' },
    { title: '状态', dataIndex: 'status', render: (value: JobStatus) => <Tag color={colors[value]}>{value}</Tag> },
    { title: '步骤', key: 'steps', render: (_: unknown, row: JobInfo) => `${row.steps.filter((s) => s.status === 'succeeded' || s.status === 'skipped').length}/${row.steps.length}` },
    {
      title: '耗时', key: 'duration',
      render: (_: unknown, row: JobInfo) => row.startedAt
        ? `${Math.round((Date.parse(row.finishedAt ?? new Date().toISOString()) - Date.parse(row.startedAt)) / 1000)}s`
        : '-'
    },
    { title: '创建时间', dataIndex: 'createdAt', render: (value: string) => new Date(value).toLocaleString() },
    {
      title: '操作', key: 'actions',
      render: (_: unknown, row: JobInfo) => (
        <Space>
          <Button type="link" onClick={() => setSelected(row.id)}>查看日志</Button>
          {['failed', 'cancelled'].includes(row.status) ? (
            <Button type="link" onClick={() => api.createJob({ serverId: row.serverId, packCode: row.packCode }).then(() => load())}>重试</Button>
          ) : null}
        </Space>
      )
    }
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between', alignItems: 'center' }}>
        <Typography.Title level={3} style={{ marginBottom: 0 }}>作业中心</Typography.Title>
        <Space>
          <Select
            value={filter}
            onChange={setFilter}
            style={{ width: 150 }}
            options={[
              { value: 'all', label: '全部状态' },
              ...Object.keys(colors).map((status) => ({ value: status, label: status }))
            ]}
          />
          <Button onClick={load}>刷新</Button>
        </Space>
      </div>
      {error ? <AppError error={error} onRetry={load} /> : null}
      <Table<JobInfo>
        rowKey="id"
        dataSource={filter === 'all' ? jobs : jobs.filter((job) => job.status === filter)}
        columns={columns}
        pagination={{ pageSize: 20 }}
        scroll={{ x: 1000 }}
      />
      <JobLogDrawer jobId={selected} open={Boolean(selected)} onClose={() => setSelected(undefined)} />
    </Space>
  );
}
