// Every path and method goes to the staged program, evaluated per request
// (never prerendered) with the runtime's environment.
import handle from '../../handler.mjs';

export const dynamic = 'force-dynamic';

const respond = (request) => handle(request, process.env);

export { respond as GET, respond as POST, respond as PUT, respond as PATCH, respond as DELETE };
