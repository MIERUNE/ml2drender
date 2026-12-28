import { createEndpoint } from './session.ts';

const receive = createEndpoint((message, transfer = []) => self.postMessage(message, { transfer }));
self.onmessage = event => receive(event.data);
