from fastapi import FastAPI

app = FastAPI()


@app.get("/json")
async def read():
    return {"id": 1, "name": "Ada"}
