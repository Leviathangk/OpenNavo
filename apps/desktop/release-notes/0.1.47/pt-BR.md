## Correções

- Corrigido o Controle de ventoinhas ficar preso em «O assistente de ventoinhas não responde» ou falhar ao reinstalar: a reinstalação agora aguarda o macOS concluir o desregistro do assistente anterior antes de registrá-lo novamente, diferencia corretamente erros de assinatura e de disponibilidade e aguarda brevemente o novo assistente iniciar.
- Remover um assistente de ventoinhas antigo que rejeita a assinatura do OpenNavo não é mais bloqueado, e builds não empacotados ou sem assinatura mostram o assistente como não instalado em vez de instalado, mas sem resposta.
- Alterações nas configurações das ventoinhas e ações do assistente feitas enquanto outra ação ainda está em execução agora são aplicadas em ordem sem perder alterações na fila, e o estado do assistente é atualizado após erros relacionados ao estado.
