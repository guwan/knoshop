import { useEffect, useState } from 'react';
import { App, Button, Space, Table, Tag, Typography } from 'antd';
import { adminApi, type AuditRow } from '../../services/api';

export function AuditLogsPage() {
  const { message } = App.useApp();
  const [rows, setRows] = useState<AuditRow[]>([]);
  const load = () => adminApi.auditLogs().then(setRows).catch((error) => message.error(String(error)));
  useEffect(() => { load(); }, []);

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
        <div><Typography.Title level={3} style={{ marginBottom: 0 }}>审计日志</Typography.Title><Typography.Text type="secondary">所有写操作与解析请求均留痕</Typography.Text></div>
        <Button onClick={load}>刷新</Button>
      </div>
      <Table rowKey="id" dataSource={rows} pagination={{ pageSize: 20 }} columns={[
        { title: '时间', dataIndex: 'ts', render: (v: string) => new Date(v).toLocaleString() },
        { title: '操作人', dataIndex: 'operator' },
        { title: '动作', dataIndex: 'action', render: (v: string) => <Tag color={v.includes('delete') ? 'red' : 'blue'}>{v}</Tag> },
        { title: '目标', dataIndex: 'target' },
        { title: '变更后', dataIndex: 'afterJson', render: (v?: string) => v ? <Typography.Text code ellipsis>{v.slice(0, 120)}</Typography.Text> : '-' }
      ]} scroll={{ x: 900 }} />
    </Space>
  );
}
