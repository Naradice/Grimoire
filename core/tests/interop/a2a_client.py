"""An independent A2A 1.0 client, built on the official Python SDK, for Core's interoperability tests.

Usage: python a2a_client.py <agent base url> <token> <brief>
Discovers the agent by its card, sends the brief as a stream and prints one JSON line:
the card's name, every state seen, the last status text, and the task as read afterwards.
"""

import asyncio
import json
import sys
import uuid

import httpx
from google.protobuf.json_format import MessageToDict

from a2a.client import A2ACardResolver, ClientConfig, ClientFactory
from a2a.types.a2a_pb2 import GetTaskRequest, Message, Part, Role, SendMessageRequest


async def main(base: str, token: str, brief: str) -> None:
    async with httpx.AsyncClient(headers={"Authorization": f"Bearer {token}"}, timeout=60) as http:
        card = await A2ACardResolver(httpx_client=http, base_url=base).get_agent_card()
        client = ClientFactory(
            ClientConfig(httpx_client=http, supported_protocol_bindings=["HTTP+JSON"], streaming=True)
        ).create(card)
        message = Message(message_id=str(uuid.uuid4()), role=Role.ROLE_USER, parts=[Part(text=brief)])
        task_id, states, text = None, [], ""
        async for event in client.send_message(SendMessageRequest(message=message)):
            found = MessageToDict(event)
            status = None
            if "task" in found:
                task_id = found["task"]["id"]
                status = found["task"]["status"]
            elif "statusUpdate" in found:
                status = found["statusUpdate"]["status"]
            if status:
                states.append(status["state"])
                text = " ".join(part.get("text", "") for part in status.get("message", {}).get("parts", [])) or text
        read = MessageToDict(await client.get_task(GetTaskRequest(id=task_id)))
        print(json.dumps({"name": card.name, "states": states, "text": text, "task": read}))


asyncio.run(main(*sys.argv[1:4]))
