import { registerWorker } from 'iii-sdk'

const iii = registerWorker(process.env.III_URL)
iii.registerFunction('hello::node', async () => ({ ok: true }))
