# Shared projects

A private project lives on one of your machines. A shared project lives on the
server: it stores the project's name, description, colour, its members and
which machines are linked to it. Sessions stay on the machines that run them.
Members link their own machines to the project and start sessions in it.

## Move sessions into a project across machines

In the hosted app, drag a session onto a project in the session rail. If
the project lives on another paired machine, confirm that you want to make
it a restricted server project. The rail then groups sessions from linked
machines under one heading. Each session keeps its machine label.

You can also select an existing server project from a session's **Project**
menu. Confirm the link if the machine is joining the project for the first
time. Conversations then updates the session's project on its machine.

To share the project, add people under **Members** and send them the project
page link. Under **Connected machines**, use **Manage host access** on each
machine whose sessions they should see. Each machine approves and enforces
access to its project sessions.

## Make a private project shared

Open the private project on your own paired machine, signed in to the server,
and choose **Make shared**. The project keeps its id, so links and access you
already gave on the machine keep working. The server creates a restricted
project with you as owner and links that machine.

You can only do this from a machine you paired with your own account. Your
machine must run a version that supports it, and so must the server. If either
is older you get a message saying which one to update.

## How it works

1. Your machine signs a short-lived claim (5 minutes): "this account may create
   the shared project with this id, and this machine holds it".
2. The browser sends it to `POST /api/projects/share-claim` with
   `{name, description?, color?, claim: {host_key, op, sig}, host_label?}`.
3. The server checks the signature, that the claim names the signed-in account,
   and that the id is a lowercase UUID. In one transaction it refuses ids that
   exist or that it has recorded as deleted (409), creates the project under
   that id and links the machine. The response is 201 with the project.

A server without this route answers 404 or 405, and the app says the server
is on an older version.

Deleted ids are not reused: from this version on, the server records the id of
every deleted project and refuses it. Projects deleted before the upgrade were
not recorded, so their ids could be claimed again.

## Known limitation

Someone who knows a private project's id (for example from a share link) can
sign a claim with their own machine and take that id first. The owner then
gets the 409 message and should create a new project instead. The id gives no
access to the project's sessions.
