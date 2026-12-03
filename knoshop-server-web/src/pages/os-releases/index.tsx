import { useEffect, useState } from 'react';
import { App, Button, Form, Input, Modal, Space, Switch, Table, Tag, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { adminApi, type OsReleaseRow } from '../../services/api';

export function OsReleasesPage() {
  const { message, modal } = App.useApp();
  const [rows, setRows] = useState<OsReleaseRow[]>([]);
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<OsReleaseRow>();
  const [form] = Form.useForm<OsReleaseRow>();

  const load = () => adminApi.osReleases().then(setRows).catch((error) => message.error(String(error)));
  useEffect(() => { load(); }, []);

  const save = async (row: OsReleaseRow) => {
    try {
      if (row.id) await adminApi.updateOsRelease(row.id, row);
      else await adminApi.createOsRelease(row);
      message.success('已保存，解析缓存已失效');
      setOpen(false); load();
    } catch (error) { message.error(String(error)); }
  };

  const columns: ColumnsType<OsReleaseRow> = [
    { title: '发行版', dataIndex: 'family', render: (v: string) => <Tag color="blue">{v}</Tag> },
    { title: '版本', dataIndex: 'version' },
    { title: '架构', dataIndex: 'arch' },
    { title: '代号', dataIndex: 'codename' },
    { title: 'EOL', dataIndex: 'eolDate' },
    { title: '启用', dataIndex: 'enabled', render: (v: boolean, row) => <Switch checked={v} onChange={(next) => save({ ...row, enabled: next })} /> },
    {
      title: '操作', key: 'actions',
      render: (_: unknown, row) => (
        <Space>
          <Button type="link" onClick={() => { setEditing(row); form.setFieldsValue(row); setOpen(true); }}>编辑</Button>
          <Button type="link" danger onClick={() => modal.confirm({ title: `删除 ${row.family} ${row.version}/${row.arch}？`, onOk: async () => { await adminApi.deleteOsRelease(row.id!); load(); } })}>删除</Button>
        </Space>
      )
    }
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
        <div><Typography.Title level={3} style={{ marginBottom: 0 }}>OS 矩阵</Typography.Title><Typography.Text type="secondary">维护发行版、版本、架构与 EOL</Typography.Text></div>
        <Button type="primary" onClick={() => { setEditing(undefined); form.resetFields(); form.setFieldsValue({ enabled: true, arch: 'x86_64' }); setOpen(true); }}>新增</Button>
      </div>
      <Table rowKey="id" dataSource={rows} columns={columns} pagination={{ pageSize: 20 }} />
      <Modal title={editing ? '编辑 OS' : '新增 OS'} open={open} onCancel={() => setOpen(false)} onOk={async () => save(await form.validateFields())}>
        <Form form={form} layout="vertical">
          <Form.Item name="family" label="发行版" rules={[{ required: true }]}><Input placeholder="ubuntu" /></Form.Item>
          <Form.Item name="version" label="版本" rules={[{ required: true }]}><Input placeholder="26.04" /></Form.Item>
          <Form.Item name="arch" label="架构" rules={[{ required: true }]}><Input placeholder="x86_64 / arm64 / any" /></Form.Item>
          <Form.Item name="codename" label="代号"><Input /></Form.Item>
          <Form.Item name="eolDate" label="EOL 日期"><Input placeholder="YYYY-MM-DD" /></Form.Item>
          <Form.Item name="enabled" label="启用" valuePropName="checked"><Switch /></Form.Item>
        </Form>
      </Modal>
    </Space>
  );
}
