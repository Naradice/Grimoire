"""An independent A2A 1.0 agent, built on the official Python SDK, for Core's interoperability tests.

Usage: python a2a_agent.py <port file> [--token TOKEN] [--no-streaming]
Listens on a free local port and writes it to the port file.

What a task does is read from the first line of its brief:
  complete  work, then one artifact and a result
  ask       require input, then complete with what was answered
  slow      stay working until canceled
  fail      fail
"""

import argparse
import asyncio
import socket
import sys

import uvicorn
from starlette.applications import Starlette
from starlette.middleware.base import BaseHTTPMiddleware
from starlette.responses import JSONResponse

from a2a.server.agent_execution import AgentExecutor
from a2a.server.request_handlers import DefaultRequestHandler
from a2a.server.routes import create_agent_card_routes, create_rest_routes
from a2a.server.tasks import InMemoryTaskStore, TaskUpdater
from a2a.types.a2a_pb2 import (
    AgentCapabilities,
    AgentCard,
    AgentInterface,
    AgentSkill,
    Part,
    Task,
    TaskState,
    TaskStatus,
)

# What each task was asked first, so that an answer is told apart from a brief.
briefs: dict[str, str] = {}


class Executor(AgentExecutor):
    async def execute(self, context, event_queue):
        updater = TaskUpdater(event_queue, context.task_id, context.context_id)
        said = context.get_user_input()
        if context.current_task is None:
            briefs[context.task_id] = said
            await event_queue.enqueue_event(
                Task(
                    id=context.task_id,
                    context_id=context.context_id,
                    status=TaskStatus(state=TaskState.TASK_STATE_SUBMITTED),
                    history=[context.message],
                )
            )
            answer = None
        else:
            answer = said
        kind = briefs.get(context.task_id, said).split()[0]
        await updater.start_work(updater.new_agent_message([Part(text='on it')]))
        await asyncio.sleep(0.3)
        if kind == 'ask' and answer is None:
            await updater.requires_input(updater.new_agent_message([Part(text='which colour?')]))
        elif kind == 'fail':
            await updater.failed(updater.new_agent_message([Part(text='it broke')]))
        elif kind == 'slow':
            await asyncio.sleep(600)
        else:
            await updater.add_artifact([Part(text='artifact body')], artifact_id='report', name='report.txt')
            result = f'done: {answer}' if answer else 'done: all good'
            await updater.complete(updater.new_agent_message([Part(text=result)]))

    async def cancel(self, context, event_queue):
        await TaskUpdater(event_queue, context.task_id, context.context_id).cancel()


class Token(BaseHTTPMiddleware):
    def __init__(self, app, token):
        super().__init__(app)
        self.token = token

    async def dispatch(self, request, call_next):
        if request.headers.get('authorization') != f'Bearer {self.token}':
            return JSONResponse({'error': {'code': 401, 'status': 'UNAUTHENTICATED'}}, status_code=401)
        return await call_next(request)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('port_file')
    parser.add_argument('--token')
    parser.add_argument('--no-streaming', action='store_true')
    args = parser.parse_args()

    listener = socket.socket()
    listener.bind(('127.0.0.1', 0))
    port = listener.getsockname()[1]
    url = f'http://127.0.0.1:{port}/a2a'
    card = AgentCard(
        name='Interop agent',
        description='Does what its brief says.',
        version='1',
        supported_interfaces=[AgentInterface(url=url, protocol_binding='HTTP+JSON', protocol_version='1.0')],
        capabilities=AgentCapabilities(streaming=not args.no_streaming),
        default_input_modes=['text/plain'],
        default_output_modes=['text/plain'],
        skills=[AgentSkill(id='do', name='Do', description='Does it', tags=['test'])],
    )
    handler = DefaultRequestHandler(agent_executor=Executor(), task_store=InMemoryTaskStore(), agent_card=card)
    app = Starlette(routes=create_agent_card_routes(card) + create_rest_routes(handler, path_prefix='/a2a'))
    if args.token:
        app.add_middleware(Token, token=args.token)
    config = uvicorn.Config(app, log_level='warning')
    server = uvicorn.Server(config)
    with open(args.port_file, 'w', encoding='ascii') as out:
        out.write(str(port))
    asyncio.run(server.serve(sockets=[listener]))


if __name__ == '__main__':
    sys.exit(main())
