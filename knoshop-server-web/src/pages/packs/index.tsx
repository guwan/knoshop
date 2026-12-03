import { useEffect, useState } from 'react';
import { App, Button, Space, Switch, Table, Tag, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { adminApi } from '../../services/api';

type PackRow = { id: string; code: string; name: string; description?: string; enabled: boolean };

export function PacksPage() {
  const { message } = App.useApp();
  const [rows, setRows] = useState<PackRow[]>([]);
  const load = () => adminApi.packs().then(setRows).catch((error) => message.error(String(error)));
  useEffect(() => { load(); }, []);

  const columns: ColumnsType<PackRow> = [
    { title: '代码', dataIndex: 'code', render: (v: string) => <Tag color="blue">{v}</Tag> },
    { title: '名称', dataIndex: 'name' },
    { title: '描述', dataIndex: 'description' },
    { title: '启用', dataIndex: 'enabled', render: (v: boolean, row) => (
      <Switch checked={v} onChange={async (next) => {
        try { await adminApi.togglePack(row.id, next); message.success('已保存'); load(); }
        catch (error) { message.error(String(error)); }
      }} />
    ) }
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div><Typography.Title level={3} style={{ marginBottom: 0 }}>服务包编排</Typography.Title><Typography.Text type="secondary">只有启用且已发布的包参与解析；变更立即失效缓存</Typography.Text></div>
      <Table rowKey="id" dataSource={rows} columns={columns} pagination={false} />
      <Button onClick={load}>刷新</Button>
    </Space>
  );
}
