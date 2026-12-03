import { useEffect, useState } from 'react';
import { App, Button, Form, Input, Modal, Select, Space, Switch, Table, Tag, Typography } from 'antd';
import type { ColumnsType } from 'antd/es/table';
import { adminApi, type OsReleaseRow, type SoftwareVersionRow } from '../../services/api';

const methods = ['apt', 'yum', 'apk', 'tarball', 'binary', 'bundled'];

export function SoftwareVersionsPage() {
  const { message, modal } = App.useApp();
  const [rows, setRows] = useState<SoftwareVersionRow[]>([]);
  const [oses, setOses] = useState<OsReleaseRow[]>([]);
  const [open, setOpen] = useState(false);
  const [editing, setEditing] = useState<SoftwareVersionRow>();
  const [form] = Form.useForm<SoftwareVersionRow>();

  const load = () => Promise.all([adminApi.softwareVersions(), adminApi.osReleases()])
    .then(([versions, osRows]) => { setRows(versions); setOses(osRows); })
    .catch((error) => message.error(String(error)));
  useEffect(() => { load(); }, []);

  const save = async (row: SoftwareVersionRow) => {
    try {
      if (row.id) await adminApi.updateSoftwareVersion(row.id, row);
      else await adminApi.createSoftwareVersion(row);
      message.success('已保存');
      setOpen(false); load();
    } catch (error) { message.error(String(error)); }
  };

  const osLabel = (id: string) => {
    const os = oses.find((item) => item.id === id);
    return os ? `${os.family} ${os.version}/${os.arch}` : id.slice(0, 8);
  };

  const columns: ColumnsType<SoftwareVersionRow> = [
    { title: '软件', dataIndex: 'softwareKey', render: (v: string) => <Tag>{v}</Tag> },
    { title: 'OS', dataIndex: 'osReleaseId', render: (v: string) => osLabel(v) },
    { title: '版本', dataIndex: 'version' },
    { title: '方式', dataIndex: 'method', render: (v: string) => <Tag color="cyan">{v}</Tag> },
    { title: '来源', dataIndex: 'source' },
    { title: '发布', dataIndex: 'published', render: (v: boolean, row) => <Switch checked={v} onChange={(next) => save({ ...row, published: next })} /> },
    {
      title: '操作', key: 'actions',
      render: (_: unknown, row) => (
        <Space>
          <Button type="link" onClick={() => { setEditing(row); form.setFieldsValue(row); setOpen(true); }}>编辑</Button>
          <Button type="link" danger onClick={() => modal.confirm({ title: '删除该版本？', onOk: async () => { await adminApi.deleteSoftwareVersion(row.id!); load(); } })}>删除</Button>
        </Space>
      )
    }
  ];

  return (
    <Space direction="vertical" size={16} style={{ width: '100%' }}>
      <div style={{ display: 'flex', justifyContent: 'space-between' }}>
        <div><Typography.Title level={3} style={{ marginBottom: 0 }}>软件与版本</Typography.Title><Typography.Text type="secondary">未发布（published=false）的版本不参与解析</Typography.Text></div>
        <Button type="primary" onClick={() => { setEditing(undefined); form.resetFields(); form.setFieldsValue({ method: 'tarball', published: true }); setOpen(true); }}>新增版本</Button>
      </div>
      <Table rowKey="id" dataSource={rows} columns={columns} pagination={{ pageSize: 20 }} scroll={{ x: 900 }} />
      <Modal title={editing ? '编辑版本' : '新增版本'} open={open} onCancel={() => setOpen(false)} onOk={async () => save(await form.validateFields())}>
        <Form form={form} layout="vertical">
          <Form.Item name="softwareKey" label="软件 key" rules={[{ required: true }]}><Input placeholder="nginx" /></Form.Item>
          <Form.Item name="osReleaseId" label="OS 行" rules={[{ required: true }]}>
            <Select options={oses.map((os) => ({ value: os.id, label: `${os.family} ${os.version}/${os.arch}` }))} />
          </Form.Item>
          <Form.Item name="version" label="版本号" rules={[{ required: true }]}><Input placeholder="1.28.0" /></Form.Item>
          <Form.Item name="method" label="安装方式" rules={[{ required: true }]}><Select options={methods.map((m) => ({ value: m, label: m }))} /></Form.Item>
          <Form.Item name="source" label="来源" rules={[{ required: true }]}><Input placeholder="nginx.org / https://nodejs.org" /></Form.Item>
          <Form.Item name="packageName" label="包名"><Input /></Form.Item>
          <Form.Item name="vendor" label="厂商"><Input /></Form.Item>
          <Form.Item name="notes" label="备注"><Input.TextArea /></Form.Item>
          <Form.Item name="published" label="已发布" valuePropName="checked"><Switch /></Form.Item>
        </Form>
      </Modal>
    </Space>
  );
}
